//! `mori uninstall` end to end over a scratch home, under the fake
//! activation guard.

use crate::args::{Parsed, parse_bytes};
use crate::install::activation::{Diagnostic, fake};
use crate::install::engine::sandbox::{isolated, read, write};
use std::path::Path;

const CACHE: &[(&str, &str)] = &[("CBM_CACHE_DIR", "{home}/cache")];
const SUFFIXES: [&str; 6] = [
    ".db",
    ".db-wal",
    ".db-shm",
    ".db-journal",
    ".db.tmp",
    ".db.tmp-wal",
];

fn binary(home: &str) -> String {
    let leaf = if cfg!(windows) {
        "codebase-memory-mcp.exe"
    } else {
        "codebase-memory-mcp"
    };
    format!("{home}/.local/bin/{leaf}")
}

fn absent(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_err()
}

/// `mori uninstall <args>` as the process runs it: the command line parser
/// first, which answers help and usage errors itself.
fn uninstall(
    args: &[&[u8]],
    input: &mut impl std::io::Read,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> i32 {
    let args: Vec<&[u8]> = [b"uninstall".as_slice()]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    match parse_bytes(&args) {
        Ok(Parsed::Uninstall(options)) => {
            super::uninstall(&options, input, out, err)
        }
        Ok(other) => panic!("{other:?}"),
        Err(error) => {
            let _ = if error.use_stderr() {
                write!(err, "{error}")
            } else {
                write!(out, "{error}")
            };
            error.exit_code()
        }
    }
}

/// What one uninstall returned and printed.
struct Run {
    status: i32,
    out: String,
    err: String,
}

fn run_with(args: &[&[u8]], input: &mut &[u8]) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = uninstall(args, input, &mut out, &mut err);
    Run {
        status,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn run(args: &[&[u8]]) -> Run {
    run_with(args, &mut &b""[..])
}

/// `cli_uninstall_index_fixture_setup`: three indexes with their sidecars,
/// the internal store and the binary.
struct Indexes {
    files: Vec<(String, String)>,
    internal: String,
    binary: String,
}

impl Indexes {
    fn new(home: &str, tag: &str) -> Self {
        let mut files = Vec::new();
        for index in 0..3 {
            for (file, suffix) in SUFFIXES.iter().enumerate() {
                let path = format!("{home}/cache/project-{index}{suffix}");
                let body = format!("index {index} file {file} {tag}");
                write(&path, &body);
                files.push((path, body));
            }
        }
        let internal = format!("{home}/cache/_config.db");
        write(&internal, "internal store sentinel");
        let binary = binary(home);
        write(&binary, "uninstall fixture binary");
        Self {
            files,
            internal,
            binary,
        }
    }

    fn intact(&self) -> bool {
        self.files.iter().all(|(path, body)| read(path) == *body)
    }

    fn deleted(&self) -> bool {
        self.files.iter().all(|(path, _)| absent(path))
    }

    fn internal_kept(&self) -> bool {
        read(&self.internal) == "internal store sentinel"
    }

    fn binary_kept(&self) -> bool {
        read(&self.binary) == "uninstall fixture binary"
    }
}

// C: cli_suite_uses_private_activation_runtime
// The C suite pointed the real guard at a private runtime directory. A Rust
// test build has no real guard: without a fake daemon the command stops.
#[test]
fn a_command_without_a_fake_daemon_cannot_reach_a_guard() {
    isolated(CACHE, |home| {
        write(&binary(home), "binary");
        let reached = std::panic::catch_unwind(|| run(&[b"--yes"]).status);
        assert!(reached.is_err());
    });
}

// C: cli_activation_commands_reject_malformed_and_unknown_flags
#[test]
fn malformed_and_unknown_flags_fail_before_the_guard() {
    isolated(CACHE, |_home| {
        fake::install(false);
        for option in [b"--dir=/tmp/x".as_slice(), b"--skip-config=value"] {
            assert!(parse_bytes(&[b"install", option]).is_err());
        }
        assert_eq!(run(&[b"--not-an-uninstall-option"]).status, 2);
        assert!(fake::take().actions.is_empty());
    });
}

// C: cli_uninstall_quiesces_active_cohort_before_removing_binary_and_index
#[test]
fn uninstall_stops_the_daemon_before_removing_binary_and_index() {
    isolated(CACHE, |home| {
        let index = format!("{home}/cache/project.db");
        write(&index, "index must survive active-daemon refusal");
        write(&binary(home), "binary must survive active-daemon refusal");

        fake::install(false);
        let run = run(&[b"--yes", b"--delete-indexes"]);
        let guard = fake::take();

        assert_eq!(run.status, 0, "{}{}", run.out, run.err);
        assert!(absent(&index));
        assert!(absent(&binary(home)));
        assert_eq!(guard.actions, [super::ACTIVATION_UNINSTALL]);
        assert_eq!(
            guard.events,
            [
                "requested",
                "lock",
                "unlock",
                "shutdown",
                "lock",
                "daemon_stopped",
                "mutation",
                "unlock",
                "completed"
            ]
        );
        assert!(guard.diagnostics.is_empty());
    });
}

// C: cli_uninstall_preserves_binary_and_index_when_cohort_does_not_drain
#[test]
fn uninstall_keeps_binary_and_index_when_the_daemon_will_not_stop() {
    isolated(CACHE, |home| {
        let index = format!("{home}/cache/project.db");
        write(&index, "index must survive uninstall race");
        write(&binary(home), "binary must survive uninstall race");

        fake::install(true);
        let run = run(&[b"--yes", b"--delete-indexes"]);
        let guard = fake::take();

        assert_eq!(run.status, 1);
        assert_eq!(read(&index), "index must survive uninstall race");
        assert_eq!(read(&binary(home)), "binary must survive uninstall race");
        assert_eq!(
            guard.events,
            ["requested", "lock", "unlock", "shutdown", "failed"]
        );
        assert_eq!(guard.diagnostics, [Diagnostic::Busy]);
    });
}

// C: cli_uninstall_auto_answers_keep_indexes_without_delete_indexes
#[test]
fn auto_answers_keep_the_indexes() {
    isolated(CACHE, |home| {
        for answer in [b"--yes".as_slice(), b"-y", b"--no", b"-n"] {
            let indexes = Indexes::new(home, "keep");
            fake::install(false);
            let run = run(&[answer]);
            fake::take();
            assert_eq!(run.status, 0, "{}{}", run.out, run.err);
            assert!(indexes.intact());
            assert!(absent(&indexes.binary));
            assert!(indexes.internal_kept());
        }
    });
}

// C: cli_uninstall_delete_indexes_is_explicit_and_overrides_no
#[test]
fn delete_indexes_is_explicit_and_overrides_no() {
    isolated(CACHE, |home| {
        let cases: [&[&[u8]]; 4] = [
            &[b"--delete-indexes"],
            &[b"--yes", b"--delete-indexes"],
            &[b"--no", b"--delete-indexes"],
            &[b"--delete-indexes", b"--no"],
        ];
        for args in cases {
            let indexes = Indexes::new(home, "delete");
            fake::install(false);
            let run = run(args);
            let guard = fake::take();
            assert_eq!(run.status, 0, "{}{}", run.out, run.err);
            assert_eq!(guard.actions.len(), 1);
            assert!(indexes.deleted());
            assert!(absent(&indexes.binary));
            assert!(indexes.internal_kept());
        }
    });
}

// C: cli_uninstall_delete_indexes_dry_run_keeps_files
#[test]
fn delete_indexes_dry_run_keeps_files() {
    isolated(CACHE, |home| {
        let indexes = Indexes::new(home, "dry");
        fake::install(false);
        let run = run(&[b"--dry-run", b"--delete-indexes", b"--no"]);
        let guard = fake::take();
        assert_eq!(run.status, 0, "{}{}", run.out, run.err);
        assert!(guard.actions.is_empty());
        assert!(indexes.intact());
        assert!(indexes.binary_kept());
        assert!(indexes.internal_kept());
        assert!(run.out.contains("indexes would be deleted"), "{}", run.out);
    });
}

// C: cli_uninstall_non_tty_affirmative_input_keeps_indexes
#[test]
fn affirmative_input_without_a_terminal_keeps_indexes() {
    isolated(CACHE, |home| {
        let indexes = Indexes::new(home, "notty");
        let mut input = &b"y\n"[..];
        fake::install(false);
        let run = run_with(&[], &mut input);
        fake::take();
        assert_eq!(run.status, 0, "{}{}", run.out, run.err);
        assert_eq!(input, b"y\n", "the answer must stay unread");
        assert!(indexes.intact());
        assert!(indexes.internal_kept());
        assert!(absent(&indexes.binary));
        assert!(run.out.contains("--delete-indexes"), "{}", run.out);
        assert!(run.out.contains(&format!("{home}/cache")), "{}", run.out);
        assert!(!run.out.contains("Delete these indexes?"), "{}", run.out);
        assert!(!run.err.contains("requires a terminal"), "{}", run.err);
    });
}

// C: cli_uninstall_delete_indexes_help_and_invalid_options_preserve_files
#[test]
fn help_and_invalid_options_change_nothing() {
    isolated(CACHE, |home| {
        let cases: [(&[&[u8]], i32); 5] = [
            (&[b"--yes", b"--delete-indexes", b"--help"], 0),
            (&[b"--delete-indexes", b"--unknown"], 2),
            (&[b"--delete-indexes", b"--dir="], 1),
            (&[b"--delete-indexes", b"--dir"], 2),
            (&[b"--delete-indexes", b"--dir", b"-y"], 2),
        ];
        for (args, status) in cases {
            let indexes = Indexes::new(home, "early");
            fake::install(false);
            let run = run(args);
            let guard = fake::take();
            assert_eq!(run.status, status, "{}{}", run.out, run.err);
            assert!(guard.actions.is_empty());
            assert!(indexes.intact());
            assert!(indexes.binary_kept());
            assert!(indexes.internal_kept());
        }
    });
}

// C: cli_uninstall_removes_binary_and_index_when_agent_config_cleanup_fails
// The command half; engine/editor_agents_pass_test.rs holds the agent half.
#[cfg(unix)]
#[test]
fn a_config_that_cannot_be_cleaned_does_not_keep_binary_and_index() {
    isolated(CACHE, |home| {
        let index = format!("{home}/cache/project.db");
        write(&index, "index must go even when a config cannot be cleaned");
        write(
            &binary(home),
            "binary must go even when a config cannot be cleaned",
        );
        let config = format!("{home}/.cursor/mcp.json");
        std::fs::create_dir_all(format!("{home}/.cursor")).unwrap();
        std::os::unix::fs::symlink(
            format!("{home}/.dotfiles/cursor/mcp.json"),
            &config,
        )
        .unwrap();

        fake::install(false);
        let run = run(&[b"--yes", b"--delete-indexes"]);
        fake::take();

        assert_ne!(run.status, 0);
        assert!(absent(&binary(home)));
        assert!(absent(&index));
        assert!(Path::new(&config).is_symlink());
        assert!(run.err.contains(&config), "{}", run.err);
    });
}

/// `mori uninstall` with output that may hold a path that is not UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
fn run_bytes(args: &[&[u8]]) -> (i32, Vec<u8>, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    fake::install(false);
    let status = uninstall(args, &mut &b""[..], &mut out, &mut err);
    fake::take();
    (status, out, String::from_utf8_lossy(&err).into_owned())
}

// A home that is not UTF-8 loses its binary like any other and the run
// exits 0, and the installation in the scratch home beside it stays whole.
// The reference C removed the binary too, then exited 1: its text editors
// refused every path that is not UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_home_that_is_not_utf8_is_uninstalled() {
    use std::os::unix::ffi::OsStrExt;
    isolated(CACHE, |home| {
        let fallback = Indexes::new(home, "fallback");
        let odd =
            Path::new(home).join(std::ffi::OsStr::from_bytes(b"home-\xff"));
        let installed = odd.join(".local/bin/codebase-memory-mcp");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "binary").unwrap();
        // SAFETY: the sandbox child runs this one test on one thread.
        unsafe { std::env::set_var("HOME", &odd) };

        let (status, out, err) = run_bytes(&[b"--yes"]);

        assert_eq!(status, 0, "{}{err}", String::from_utf8_lossy(&out));
        assert!(!installed.exists());
        let line =
            [b"Removed ", installed.as_os_str().as_bytes(), b"\n"].concat();
        assert!(
            out.windows(line.len()).any(|at| at == line),
            "{}",
            String::from_utf8_lossy(&out)
        );
        assert!(fallback.intact());
        assert!(fallback.binary_kept());
    });
}

// `--dir` is a path too. The default binary and the indexes stay.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_dir_that_is_not_utf8_is_uninstalled() {
    use std::os::unix::ffi::OsStrExt;
    isolated(CACHE, |home| {
        let fallback = Indexes::new(home, "dir");
        let dir = Path::new(home).join(std::ffi::OsStr::from_bytes(b"bin-\xff"));
        let installed = dir.join("codebase-memory-mcp");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&installed, "binary").unwrap();
        let arg = [b"--dir=", dir.as_os_str().as_bytes()].concat();

        let (status, out, err) = run_bytes(&[b"--yes", &arg]);

        assert_eq!(status, 0, "{}{err}", String::from_utf8_lossy(&out));
        assert!(!installed.exists());
        assert!(fallback.intact());
        assert!(fallback.binary_kept());
    });
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn delete_indexes_reaches_a_cache_directory_that_is_not_utf8() {
    isolated(&[("CBM_CACHE_DIR", "{home}/cache-\u{fffd}")], |home| {
        let cache =
            std::path::PathBuf::from(std::env::var_os("CBM_CACHE_DIR").unwrap());
        assert!(cache.as_os_str().as_encoded_bytes().contains(&0xff));
        std::fs::create_dir(&cache).unwrap();
        let index = cache.join("project.db");
        std::fs::write(&index, "index").unwrap();
        std::fs::write(cache.join("_config.db"), "internal").unwrap();
        write(&binary(home), "binary");

        // The listing prints the cache path as bytes, so `run` cannot
        // hold this output as text.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        fake::install(false);
        let status = uninstall(
            &[b"--yes", b"--delete-indexes"],
            &mut &b""[..],
            &mut out,
            &mut err,
        );
        fake::take();

        let out = String::from_utf8_lossy(&out);
        assert_eq!(status, 0, "{out}{}", String::from_utf8_lossy(&err));
        assert!(!index.exists());
        assert!(cache.join("_config.db").is_file());
        assert!(out.contains("Removed 1 index(es)."), "{out}");
    });
}
