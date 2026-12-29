use super::*;
use crate::args::{Parsed, parse_bytes};

/// `mori <args>` as the process runs it: the command line parser first,
/// which answers help and usage errors itself.
fn run(
    args: &[&[u8]],
    exe: Option<&Path>,
    data: Option<&Path>,
    command: impl FnMut(&Path, &[&str]) -> io::Result<Output>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    match parse_bytes(args) {
        Ok(Parsed::Update { dry_run }) => {
            super::run(dry_run, exe, data, command, out, err)
        }
        Ok(other) => panic!("{other:?}"),
        Err(error) if error.use_stderr() => {
            write!(err, "{error}").map(|()| error.exit_code())
        }
        Err(error) => write!(out, "{error}").map(|()| error.exit_code()),
    }
}

fn without_commands(args: &[&[u8]]) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(
        args,
        Some(Path::new("/old/mori")),
        None,
        |_, _| panic!("command ran"),
        &mut out,
        &mut err,
    )
    .unwrap();
    (
        status,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn unidentified_executable_gets_manual_steps() {
    let mut err = Vec::new();
    assert_eq!(
        run(
            &[b"update"],
            None,
            None,
            |_, _| panic!("command ran"),
            &mut Vec::new(),
            &mut err
        )
        .unwrap(),
        1
    );
    let err = String::from_utf8(err).unwrap();
    assert!(err.starts_with("mise does not manage this Mori binary"));
    assert!(err.contains("mise install"));
}

// An argument this command does not know must never start an upgrade.
#[test]
fn unsupported_argument_on_either_side_starts_nothing() {
    let cases: &[&[&[u8]]] = &[
        &[b"--bogus", b"update"],
        &[b"--bogus", b"update", b"--dry-run"],
        &[b"--dry-run", b"update"],
        &[b"--profile", b"--ui=true", b"update"],
        &[b"update", b"--dry-run", b"--bogus"],
        &[b"update", b"update"],
        &[b"update", b"-n"],
    ];
    for args in cases {
        let (status, out, err) = without_commands(args);
        assert_eq!((status, out.as_str()), (2, ""), "{args:?}");
        assert!(err.starts_with("error: "), "{args:?}: {err}");
    }
}

#[test]
fn help_prints_usage_and_starts_nothing() {
    for args in [
        &[b"update".as_slice(), b"--help"][..],
        &[b"update", b"-h"],
        &[b"--profile", b"update", b"--dry-run", b"--help"],
    ] {
        let (status, out, err) = without_commands(args);
        assert_eq!((status, err.as_str()), (0, ""), "{args:?}");
        assert!(out.contains("Usage: mori update [OPTIONS]"), "{out}");
        // `-h` prints the summary and `--help` the whole text.
        assert_eq!(
            out.contains("mise upgrade --no-prune"),
            args.contains(&b"--help".as_slice())
        );
    }
}

#[cfg(unix)]
#[test]
fn mise_upgrade_and_handoff() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let scratch =
        std::env::temp_dir().join(format!("mori-update-{}", std::process::id()));
    fs::create_dir(&scratch).unwrap();
    fs::set_permissions(&scratch, fs::Permissions::from_mode(0o700)).unwrap();
    let home = scratch.canonicalize().unwrap();
    fs::create_dir(home.join("bin")).unwrap();
    fs::create_dir(home.join("cache")).unwrap();
    fs::create_dir(home.join("rt")).unwrap();
    {
        let old = home.join("installs/jiyuu/1.0");
        let new = home.join("installs/jiyuu/1.1");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        let exe = old.join("mori");
        let mise = home.join("bin/mise");
        fs::write(
            &exe,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"$HOME/stopped\"\n[ \"$MODE\" != stop-fail ]\n",
        )
        .unwrap();
        fs::write(
            &mise,
            r#"#!/bin/sh
case "$1" in
where) read -r version < "$HOME/active"
       case "$MODE" in
       where-fail) echo 'where failed' >&2; exit 7;;
       where-quiet) exit 7;;
       where-relative) echo installs/jiyuu/1.0;;
       where-empty) echo;;
       where-missing) printf '%s/installs/jiyuu/9.9\n' "$HOME";;
       *) printf '%s/installs/jiyuu/%s\n' "$HOME" "$version";;
       esac;;
upgrade) [ "$2" = --no-prune ] && [ "$3" = github:Unique-Divine/jiyuu ] || exit 9
         case "$MODE" in
         upgrade|stop-fail|stop-spawn|stop-gone|profile|after-spawn) printf '1.1\n' > "$HOME/active";;
         bad-after) printf 'missing\n' > "$HOME/active";;
         fail) echo 'mise failed' >&2; exit 7;;
         quiet-fail) exit 7;;
         loud) echo upgrading; printf '1.1\n' > "$HOME/active";;
         esac;;
*) exit 9;;
esac
"#,
        )
        .unwrap();
        for file in [&exe, &mise] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        for (mode, expected, stopped, expected_calls) in [
            ("upgrade", 0, true, "where upgrade where daemon"),
            ("profile", 0, true, "where upgrade where daemon"),
            ("pin", 0, false, "where upgrade where"),
            ("dry", 0, false, "where"),
            ("dry-outside", 1, false, "where"),
            ("fail", 1, false, "where upgrade"),
            ("quiet-fail", 1, false, "where upgrade"),
            ("outside", 1, false, "where"),
            ("where-fail", 1, false, "where"),
            ("where-quiet", 1, false, "where"),
            ("where-relative", 1, false, "where"),
            ("where-empty", 1, false, "where"),
            ("where-missing", 1, false, "where"),
            ("where-spawn", 1, false, "where"),
            ("where-absent", 1, false, "where"),
            ("upgrade-spawn", 1, false, "where upgrade"),
            ("bad-after", 1, false, "where upgrade where"),
            ("after-spawn", 1, false, "where upgrade where"),
            ("stop-fail", 1, true, "where upgrade where daemon"),
            ("stop-spawn", 1, false, "where upgrade where daemon"),
            ("stop-gone", 1, false, "where upgrade where daemon"),
        ] {
            fs::write(home.join("active"), "1.0\n").unwrap();
            let _ = fs::remove_file(home.join("stopped"));
            let mut out = Vec::new();
            let mut err = Vec::new();
            let outside = home.join("manual/mori");
            let running = if mode.contains("outside") {
                &outside
            } else {
                &exe
            };
            let args: &[&[u8]] = match mode {
                "dry" | "dry-outside" => &[b"update", b"--dry-run"],
                "profile" => &[b"--profile", b"update"],
                _ => &[b"update"],
            };
            let mut calls = Vec::new();
            let status = run(
                args,
                Some(running),
                Some(&home),
                |program, args| {
                    calls.push(args[0].to_owned());
                    if mode == "where-absent"
                        || (mode == "stop-gone" && args[0] == "daemon")
                    {
                        return Err(io::ErrorKind::NotFound.into());
                    }
                    if (mode == "where-spawn" && args[0] == "where")
                        || (mode == "upgrade-spawn" && args[0] == "upgrade")
                        || (mode == "after-spawn" && calls.len() == 3)
                        || (mode == "stop-spawn" && args[0] == "daemon")
                    {
                        return Err(io::Error::other("fake spawn failure"));
                    }
                    Command::new(program)
                        .args(args)
                        .env_clear()
                        .env("PATH", home.join("bin"))
                        .env("HOME", &home)
                        .env("CBM_CACHE_DIR", home.join("cache"))
                        .env("CBM_RUNTIME_DIR", home.join("rt"))
                        .env("MODE", mode)
                        .output()
                },
                &mut out,
                &mut err,
            )
            .unwrap();
            assert_eq!(
                status,
                expected,
                "{mode}: {}",
                String::from_utf8_lossy(&err)
            );
            // Every command the run started, in order, and nothing more.
            assert_eq!(calls.join(" "), expected_calls, "{mode}");
            assert_eq!(home.join("stopped").exists(), stopped);
            if stopped {
                assert_eq!(
                    fs::read_to_string(home.join("stopped")).unwrap(),
                    "daemon stop\n"
                );
            }
            let out = String::from_utf8(out).unwrap();
            let err = String::from_utf8(err).unwrap();
            let has = |text: &str, needle: &str| {
                assert!(text.contains(needle), "{mode}: {needle:?} in {text:?}");
            };
            match mode {
                "upgrade" | "profile" => {
                    has(&out, "Mori upgraded from 1.0 to 1.1.\n");
                    assert_eq!(err, "", "{mode}");
                }
                "pin" => has(&out, "already current at 1.0"),
                "dry" => {
                    assert!(out.starts_with("Ran:\n  mise where "), "{out}");
                    has(&out, "mise upgrade --no-prune github:Unique-Divine/");
                    has(&out, &format!("{exe:?} daemon stop"));
                }
                "outside" | "dry-outside" => {
                    assert!(err.starts_with("mise does not manage"), "{err}");
                    has(&err, "mise install");
                    assert_eq!(out, "", "{mode}");
                }
                "fail" => {
                    has(&err, "mise failed\n");
                    has(&err, "error: mise upgrade failed (exit status: 7)");
                }
                "quiet-fail" => assert_eq!(
                    err,
                    "error: mise upgrade failed (exit status: 7)\n"
                ),
                "where-fail" => {
                    has(&err, "mise where failed (exit status: 7): where failed")
                }
                "where-quiet" => {
                    has(&err, "error: mise where failed (exit status: 7)\n")
                }
                "where-relative" => has(
                    &err,
                    r#"mise where printed "installs/jiyuu/1.0", which is not"#,
                ),
                "where-empty" => has(&err, r#"mise where printed "", which"#),
                "where-missing" => has(&err, "/installs/jiyuu/9.9\": "),
                "bad-after" | "after-spawn" => {
                    let reason = if mode == "bad-after" {
                        "/installs/jiyuu/missing\": "
                    } else {
                        "fake spawn failure"
                    };
                    has(&err, reason);
                    has(&err, "`mise upgrade` succeeded, but the selected");
                    has(&err, &format!("\n  {exe:?} daemon stop\n"));
                    let active = fs::read_to_string(home.join("active"));
                    assert_eq!(active.unwrap() == "1.1\n", mode != "bad-after");
                }
                "stop-gone" => {
                    has(&out, "Mori upgraded from 1.0 to 1.1.\n");
                    has(&err, &format!("old Mori executable {exe:?} no longer"));
                    has(&err, "may still be running. `mori daemon stop`");
                    assert!(!err.contains("is still running"), "{err}");
                }
                "where-absent" => has(&err, "mise was not found on PATH"),
                "stop-fail" => {
                    has(&out, "Mori upgraded from 1.0 to 1.1.\n");
                    has(
                        &err,
                        "error: stopping the old Mori daemon failed \
                         (exit status: 1)\n",
                    );
                    has(&err, "The upgrade completed, but the old daemon");
                    has(&err, &format!("\n  {exe:?} daemon stop\n"));
                }
                "stop-spawn" => {
                    has(&err, "fake spawn failure");
                    has(&err, &format!("\n  {exe:?} daemon stop\n"));
                }
                _ => has(&err, "fake spawn failure"),
            }
        }
        // A failed write after the version changed still stops the daemon.
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for mode in ["upgrade", "loud", "stop-fail"] {
            fs::write(home.join("active"), "1.0\n").unwrap();
            let _ = fs::remove_file(home.join("stopped"));
            let mut err = Vec::new();
            let result = run(
                &[b"update"],
                Some(&exe),
                Some(&home),
                |program, args| {
                    Command::new(program)
                        .args(args)
                        .env_clear()
                        .env("PATH", home.join("bin"))
                        .env("HOME", &home)
                        .env("MODE", mode)
                        .output()
                },
                &mut Broken,
                &mut err,
            );
            assert_eq!(result.unwrap_err().to_string(), "closed", "{mode}");
            assert!(home.join("stopped").exists(), "{mode}");
            // Stderr still names the way to finish a refused stop.
            let err = String::from_utf8(err).unwrap();
            assert_eq!(
                err.contains(&format!("\n  {exe:?} daemon stop\n")),
                mode == "stop-fail",
                "{mode}: {err}"
            );
        }
    }
    fs::remove_dir_all(scratch).unwrap();
}
