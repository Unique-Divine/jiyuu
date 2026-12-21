use super::*;

#[test]
fn dry_run_never_invokes_a_command() {
    let mut out = Vec::new();
    assert_eq!(
        run(
            &[b"--dry-run"],
            Some(Path::new("/old/mori")),
            None,
            |_, _| panic!("command ran"),
            &mut out,
            &mut Vec::new()
        )
        .unwrap(),
        0
    );
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("mise upgrade --no-prune"));
    assert!(out.contains(r#""/old/mori" daemon stop"#));
}

#[test]
fn unidentified_executable_gets_manual_steps() {
    let mut err = Vec::new();
    assert_eq!(
        run(
            &[],
            None,
            None,
            |_, _| panic!("command ran"),
            &mut Vec::new(),
            &mut err
        )
        .unwrap(),
        1
    );
    assert!(String::from_utf8(err).unwrap().contains("mise install"));
}

#[test]
fn unsupported_option_keeps_the_manual_steps() {
    let mut err = Vec::new();
    assert_eq!(
        run(
            &[b"--help"],
            Some(Path::new("/old/mori")),
            None,
            |_, _| panic!("command ran"),
            &mut Vec::new(),
            &mut err
        )
        .unwrap(),
        1
    );
    assert!(String::from_utf8(err).unwrap().contains("mise install"));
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
       [ "$MODE" != where-fail ] || { echo 'where failed' >&2; exit 7; }
       printf '%s/installs/jiyuu/%s\n' "$HOME" "$version";;
upgrade) [ "$2" = --no-prune ] && [ "$3" = github:Unique-Divine/jiyuu ] || exit 9
         case "$MODE" in
         upgrade|stop-fail|stop-spawn) printf '1.1\n' > "$HOME/active";;
         bad-after) printf 'missing\n' > "$HOME/active";;
         fail) echo 'mise failed' >&2; exit 7;;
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
        for (mode, expected, stopped) in [
            ("upgrade", 0, true),
            ("pin", 0, false),
            ("fail", 1, false),
            ("outside", 1, false),
            ("where-fail", 1, false),
            ("where-spawn", 1, false),
            ("upgrade-spawn", 1, false),
            ("bad-after", 1, false),
            ("after-spawn", 1, false),
            ("stop-fail", 1, true),
            ("stop-spawn", 1, false),
        ] {
            fs::write(home.join("active"), "1.0\n").unwrap();
            let _ = fs::remove_file(home.join("stopped"));
            let mut out = Vec::new();
            let mut err = Vec::new();
            let outside = home.join("manual/mori");
            let running = if mode == "outside" { &outside } else { &exe };
            let mut where_calls = 0;
            let status = run(
                &[],
                Some(running),
                Some(&home),
                |program, args| {
                    if args[0] == "where" {
                        where_calls += 1;
                    }
                    if (mode == "where-spawn" && args[0] == "where")
                        || (mode == "upgrade-spawn" && args[0] == "upgrade")
                        || (mode == "after-spawn" && where_calls == 2)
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
            assert_eq!(home.join("stopped").exists(), stopped);
            if stopped {
                assert_eq!(
                    fs::read_to_string(home.join("stopped")).unwrap(),
                    "daemon stop\n"
                );
            }
            if mode == "pin" {
                assert!(
                    String::from_utf8_lossy(&out)
                        .contains("already current at 1.0")
                );
            }
            if mode == "fail" {
                assert!(String::from_utf8_lossy(&err).contains("mise failed"));
            }
            if mode.contains("spawn") {
                assert!(
                    String::from_utf8_lossy(&err).contains("fake spawn failure")
                );
            }
            if mode == "where-fail" {
                assert!(String::from_utf8_lossy(&err).contains("where failed"));
            }
            if mode == "outside" {
                assert!(String::from_utf8_lossy(&err).contains("mise install"));
            }
        }
    }
    fs::remove_dir_all(scratch).unwrap();
}
