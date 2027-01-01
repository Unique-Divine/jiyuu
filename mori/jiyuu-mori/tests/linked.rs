//! Compares the linked `mori` executable with the standalone C reference
//! selected by `just check-linked`. The suite requires feature `c-backend`.
#![cfg(feature = "c-backend")]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::{Connection, OpenFlags};

mod support;

const MORI: &str = env!("CARGO_BIN_EXE_mori");

fn c_binary() -> PathBuf {
    support::c_reference_bin()
        .expect("set MORI_C_REFERENCE_BIN or run just check-linked")
}

/// A short, mode-700 scratch directory: long runtime paths overflow the
/// Unix socket path limit.
struct Scratch(PathBuf);

impl Scratch {
    fn new(side: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!(
            "/tmp/mori-t{}-{n}-{side}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["cache", "rt"] {
            let path = dir.join(sub);
            fs::create_dir_all(&path).expect("create scratch dir");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("chmod scratch dir");
        }
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs `bin` with a minimal environment pointed at its own scratch caches.
fn run(bin: &Path, side: &str, args: &[&str]) -> Output {
    run_in(bin, &Scratch::new(side), args)
}

fn run_in(bin: &Path, scratch: &Scratch, args: &[&str]) -> Output {
    let mut command = command_in(bin, scratch);
    if args.contains(&"index_repository") {
        command.env("CBM_PROFILE", "1");
    }
    command.args(args).output().expect("run binary")
}

fn command_in(bin: &Path, scratch: &Scratch) -> Command {
    let mut command = Command::new(bin);
    command
        .current_dir("/")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", std::env::var_os("HOME").unwrap_or_default())
        .env("CBM_CACHE_DIR", scratch.0.join("cache"))
        .env("CBM_RUNTIME_DIR", scratch.0.join("rt"));
    command
}

/// C still names the retired `install_hooks` key in its key listings and in
/// the known-keys hint. This returns C config output without it.
fn without_install_hooks(c: &[u8]) -> Vec<u8> {
    std::str::from_utf8(c)
        .expect("config output is UTF-8")
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("  install_hooks "))
        .map(|line| match line.starts_with("Known keys:") {
            true => line.replace(" install_hooks", ""),
            false => line.to_owned(),
        })
        .collect::<String>()
        .into_bytes()
}

fn names_install_hooks(output: &Output) -> bool {
    [&output.stdout, &output.stderr]
        .iter()
        .any(|bytes| bytes.windows(13).any(|w| w == b"install_hooks"))
}

fn assert_same(args: &[&str]) {
    let c = run(&c_binary(), "c", args);
    let rs = run(Path::new(MORI), "rs", args);
    assert_same_output(args, (c.status.code(), &c.stdout, &c.stderr), &rs);
}

fn assert_same_output(
    args: &[&str],
    c: (Option<i32>, &[u8], &[u8]),
    rs: &Output,
) {
    let show = |(status, stdout, stderr): (Option<i32>, &[u8], &[u8])| {
        format!(
            "status {status:?}\nstdout {}\nstderr {}",
            String::from_utf8_lossy(stdout),
            String::from_utf8_lossy(stderr)
        )
    };
    let rs = (rs.status.code(), &rs.stdout[..], &rs.stderr[..]);
    assert_eq!(
        c,
        rs,
        "{args:?} differs\n--- C\n{}\n--- mori\n{}",
        show(c),
        show(rs)
    );
}

/// `mori --version` names `mori`; the version and everything else match C.
#[test]
fn version_matches_c() {
    let reference = c_binary();
    for args in [
        &["--version"][..],
        &["--version", "--profile"],
        &["--profile", "--version", "--help"],
    ] {
        let c = run(&reference, "c", args);
        let rs = run(Path::new(MORI), "rs", args);
        assert!(c.status.success() && rs.status.success(), "{args:?}");
        let version = c
            .stdout
            .strip_prefix(b"codebase-memory-mcp ")
            .unwrap_or_else(|| panic!("C {args:?} printed {:?}", c.stdout));
        assert_eq!(rs.stdout, [b"mori ", version].concat(), "{args:?}");
        assert_eq!(c.stderr, rs.stderr, "{args:?}");
    }
}

/// Arguments that `cli` and the roles read themselves still match C.
#[test]
fn passed_through_arguments_match_c() {
    for args in [
        &["cli", "--help", "--version"][..],
        &["cli", "--version"],
        &["hook-augment", "--event", "invalid"],
        &["--tool-profile=invalid"],
    ] {
        assert_same(args);
    }
}

/// clap prints help for the command that `--help` follows and exits 0. A
/// usage error exits 2 with nothing on stdout.
#[test]
fn help_follows_its_command_and_usage_errors_exit_2() {
    let run = |args: &[&str]| run(Path::new(MORI), "rs", args);
    for (args, usage) in [
        (&["--help"][..], "Usage: mori [OPTIONS] [COMMAND]"),
        (
            &["--profile", "--help", "cli"],
            "Usage: mori [OPTIONS] [COMMAND]",
        ),
        (&["-h", "--profile"], "Usage: mori [OPTIONS] [COMMAND]"),
        (&["help"], "Usage: mori [OPTIONS] [COMMAND]"),
        (&["help", "install"], "Usage: mori install [OPTIONS]"),
        (&["install", "--dry-run", "--help"], "Usage: mori install"),
        (
            &["uninstall", "-y", "-h"],
            "Usage: mori uninstall [OPTIONS]",
        ),
        (&["--profile", "update", "--help"], "Usage: mori update"),
        (&["config"], "Usage: mori config [OPTIONS] [COMMAND]"),
        (
            &["config", "--help"],
            "Usage: mori config [OPTIONS] [COMMAND]",
        ),
        (
            &["config", "set", "-h"],
            "Usage: mori config set [OPTIONS] <KEY> <VALUE>",
        ),
        (
            &["daemon", "--help"],
            "Usage: mori daemon [OPTIONS] <COMMAND>",
        ),
        (
            &["daemon", "start", "--open", "-h"],
            "Usage: mori daemon start",
        ),
        (&["allow-root", "--help"], "Usage: mori allow-root"),
    ] {
        let output = run(args);
        let out = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(out.contains(usage), "{args:?}: {out}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    }
    // Top-level help ends with the MCP tools and config help with the keys.
    let help = run(&["--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("search_graph"), "{help}");
    let config = run(&["config", "--help"]);
    let config = String::from_utf8_lossy(&config.stdout);
    assert!(config.contains("auto_watch"), "{config}");
    assert!(!config.contains("install_hooks"), "{config}");

    for (args, said) in [
        (&["instal"][..], "unrecognized subcommand 'instal'"),
        (&["serve", "--ui=true"], "unrecognized subcommand 'serve'"),
        (&["daemon"], "requires a subcommand"),
        (
            &["daemon", "cli", "--help"],
            "unrecognized subcommand 'cli'",
        ),
        (
            &["daemon", "status", "--bogus"],
            "unexpected argument '--bogus'",
        ),
        (&["config", "set", "auto_watch"], "<VALUE>"),
        (&["config", "unknown"], "unrecognized subcommand 'unknown'"),
        (&["install", "--bogus"], "unexpected argument '--bogus'"),
        (&["uninstall", "--dir"], "a value is required"),
        (&["--bogus", "install"], "unexpected argument '--bogus'"),
    ] {
        let output = run(args);
        let err = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(err.contains(said), "{args:?}: {err}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
    let suggested = run(&["instal"]);
    assert!(String::from_utf8_lossy(&suggested.stderr).contains("'install'"));
}

/// An argument `update` does not know, on either side of the command name,
/// is a usage error and starts nothing. `--profile` stays accepted.
#[test]
fn update_refuses_unsupported_arguments() {
    for args in [
        &["--bogus", "update"][..],
        &["--bogus", "update", "--dry-run"],
        &["--dry-run", "update"],
        &["--ui=true", "update"],
        &["update", "--bogus"],
        &["--profile", "update", "--dry-run", "--bogus"],
    ] {
        // No mise on PATH: a regression here must not reach a real upgrade.
        let output = command_in(Path::new(MORI), &Scratch::new("update-args"))
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.starts_with("error: "), "{args:?}: {err}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn informational_commands_match_c_when_stdout_fails() {
    let reference = c_binary();
    for name in ["--version", "--help"] {
        let run = |bin: &Path| {
            let full = fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap();
            command_in(bin, &Scratch::new("full-info"))
                .arg(name)
                .stdout(full)
                .output()
                .unwrap()
        };
        let c = run(&reference);
        let rs = run(Path::new(MORI));
        assert!(c.status.success() && rs.status.success(), "{name}");
        assert_eq!(c.stderr, rs.stderr, "{name}");
    }
}

#[test]
fn config_cli_matches_c_with_isolated_settings() {
    let c = c_binary();
    let native = Scratch::new("c-config");
    let rust = Scratch::new("rs-config");
    for (args, status) in [
        (&["config", "ls"][..], 0),
        (&["config", "get", "auto_watch"], 0),
        (&["config", "set", "auto_watch", "false"], 0),
        (&["config", "get", "auto_watch"], 0),
        (&["config", "reset", "auto_watch"], 0),
        (&["config", "set", "ui_port", "08080"], 0),
        (&["config", "get", "ui_port"], 0),
        (&["config", "set", "ui_port", "0"], 1),
        (&["config", "reset", "ui_port"], 0),
        (&["config", "set", "index_max_files", "4321"], 0),
        (&["config", "set", "index_max_files", "broken"], 1),
        (&["config", "get", "index_max_files"], 0),
        (&["config", "reset", "index_max_files"], 0),
        (&["config", "get", "missing"], 1),
        (&["config", "list"], 0),
    ] {
        let run = |bin: &Path, scratch: &Scratch| {
            command_in(bin, scratch)
                .env("HOME", &scratch.0)
                .args(args)
                .output()
                .unwrap()
        };
        let reference = run(&c, &native);
        let candidate = run(Path::new(MORI), &rust);
        assert_eq!(
            reference.status.code(),
            Some(status),
            "{args:?}: {reference:?}"
        );
        assert_eq!(
            candidate.status.code(),
            Some(status),
            "{args:?}: {candidate:?}"
        );
        // Only C names the retired key, and only where it lists every key.
        let lists_keys = matches!(
            args,
            ["config", "ls" | "list"] | ["config", "get", "missing"]
        );
        assert_eq!(names_install_hooks(&reference), lists_keys, "{args:?}");
        assert!(!names_install_hooks(&candidate), "{args:?}: {candidate:?}");
        assert_eq!(
            without_install_hooks(&reference.stdout),
            candidate.stdout,
            "stdout for {args:?}"
        );
        assert_eq!(
            without_install_hooks(&reference.stderr),
            candidate.stderr,
            "stderr for {args:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn config_cli_keeps_operation_status_when_stdout_fails() {
    let reference = c_binary();
    // A small result can fail while flushing. A value larger than the C
    // stdio buffer can fail during the write itself.
    let long_value = "x".repeat(32 * 1024);
    for bin in [reference.as_path(), Path::new(MORI)] {
        let scratch = Scratch::new("full-config");
        for args in [
            &["config", "--help"][..],
            &["config", "get", "auto_watch"],
            &["config", "set", "ui-lang", &long_value],
            &["config", "get", "ui-lang"],
        ] {
            let full = fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap();
            let output = command_in(bin, &scratch)
                .env("HOME", &scratch.0)
                .args(args)
                .stdout(full)
                .output()
                .unwrap();
            assert!(output.status.success(), "{bin:?}: {output:?}");
        }
        let db = Connection::open_with_flags(
            scratch.0.join("cache/_config.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let saved: String = db
            .query_row(
                "SELECT value FROM config WHERE key = 'ui-lang'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(saved == long_value, "{bin:?}: config write did not persist");
    }
}

#[test]
fn malformed_internal_roles_are_rejected_before_dispatch() {
    let fingerprint = "0123456789abcdef".repeat(4);
    let worker = [
        "cli",
        "--index-worker",
        "--index-worker-build",
        &fingerprint,
        "index_repository",
        "{}",
        "--response-out",
        "response",
    ];
    let mut worker_with_daemon_marker = worker;
    worker_with_daemon_marker[7] = "--cbm-daemon-internal";
    let overflow = format!("{}0", usize::MAX);
    let cases = [
        vec!["--help", "--cbm-daemon-internal"],
        vec!["--cbm-daemon-internal", "--cbm-daemon-permanent", "--help"],
        vec!["--help", "--index-worker"],
        worker_with_daemon_marker.to_vec(),
        [&worker[..], &["--index-worker-memory-budget-bytes", "0"]].concat(),
        [
            &worker[..],
            &["--index-worker-memory-budget-bytes", &overflow],
        ]
        .concat(),
        [
            &worker[..],
            &[
                "--index-worker-publish-fence",
                "fence",
                "--index-worker-quarantine",
                "quarantine",
            ],
        ]
        .concat(),
    ];
    for bin in [&c_binary(), Path::new(MORI)] {
        for args in &cases {
            let output = run(bin, "invalid-role", args);
            assert_eq!(output.status.code(), Some(1), "{bin:?} {args:?}");
            assert!(output.stdout.is_empty(), "{bin:?} {args:?}");
            assert_eq!(
                output.stderr, b"mori: invalid internal process arguments\n",
                "{bin:?} {args:?}"
            );
        }
    }
}

#[test]
fn top_level_selection_preserves_non_utf8_argv() {
    for bin in [&c_binary(), Path::new(MORI)] {
        let output = command_in(bin, &Scratch::new("argv"))
            .args([
                "cli".as_ref(),
                OsStr::from_bytes(b"tool-\xff"),
                "--help".as_ref(),
            ])
            .output()
            .expect("run binary");
        assert_eq!(output.status.code(), Some(1), "{bin:?}");
        assert!(output.stdout.is_empty(), "{bin:?}");
        assert_eq!(
            output.stderr, b"error: unknown tool 'tool-\xff'\n",
            "{bin:?}"
        );
    }
}

#[test]
fn list_projects_matches_c() {
    assert_same(&["cli", "list_projects"]);
}

#[test]
fn cli_and_stdio_route_project_listing_through_rust() {
    let bin = Path::new(MORI);
    let scratch = Scratch::new("project-dispatch");
    let start = command_in(bin, &scratch)
        .env("CBM_LOG_LEVEL", "debug")
        .env("CBM_LOG_FORMAT", "text")
        .args(["daemon", "start"])
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    let cli = run_in(bin, &scratch, &["cli", "--quiet", "list_projects"]);
    let stdio = run_stdio_in(
        bin,
        &scratch,
        &[],
        concat!(
            r#"{"jsonrpc":"2.0","id":"catalog","method":"tools/call","params":{"name":"list_projects","arguments":{"format":"json"}}}"#,
            "\n"
        ),
    );
    let stop = run_in(bin, &scratch, &["daemon", "stop"]);
    assert!(stop.status.success(), "{stop:?}");
    assert!(cli.status.success(), "{cli:?}");
    assert!(stdio.status.success(), "{stdio:?}");

    let reply: serde_json::Value =
        serde_json::from_slice(&stdio.stdout).unwrap();
    assert_eq!(reply["id"], "catalog");
    assert_eq!(reply["result"]["structuredContent"]["total"], 0);
    let log =
        fs::read_to_string(scratch.0.join("cache/logs/cbm-daemon.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line
                .contains("msg=list_projects.dispatch implementation=rust"))
            .count(),
        2,
        "{bin:?}: {log}"
    );
}

#[test]
fn cli_output_controls_match_c() {
    assert_same(&["cli", "--quiet", "list_projects"]);
    assert_same(&["cli", "--verbose", "list_projects", "--quiet"]);
    assert_same(&["cli", "list_projects", "--progress", "--quiet"]);
}

#[test]
fn project_pages_use_internal_identity_and_preserve_projection() {
    let scratch = Scratch::new("projects");
    let cache = scratch.0.join("cache");
    let create_project_db = |file: &str, name: &str, extra: &str, root: &str| {
        let db = rusqlite::Connection::open(cache.join(file)).unwrap();
        db.execute_batch(
            "CREATE TABLE projects (name TEXT PRIMARY KEY, indexed_at TEXT, root_path TEXT);
             CREATE TABLE nodes (project TEXT);
             CREATE TABLE edges (project TEXT);",
        ).unwrap();
        for project in [name, extra] {
            db.execute(
                "INSERT INTO projects VALUES (?1, 'now', ?2)",
                [project, root],
            )
            .unwrap();
            db.execute("INSERT INTO nodes VALUES (?1), (?1)", [project])
                .unwrap();
            db.execute("INSERT INTO edges VALUES (?1)", [project])
                .unwrap();
        }
    };
    create_project_db("renamed.db", "alpha", "alpha::missed", "/tmp/graph-root");
    create_project_db("second.db", "beta", "beta::missed", "/tmp/graph-root");
    create_project_db("a-copy.db", "beta", "beta::missed", "/tmp/graph-root");
    create_project_db("0-copy.db", "beta", "beta::missed", "/tmp/z-graph-root");
    rusqlite::Connection::open(cache.join("a-copy.db"))
        .unwrap()
        .execute("INSERT INTO nodes VALUES ('beta')", [])
        .unwrap();
    create_project_db("ambiguous.db", "skip-one", "skip-two", "/tmp/graph-root");
    fs::write(cache.join("empty.db"), "").unwrap();
    fs::write(cache.join("corrupt.db"), "not a SQLite database").unwrap();

    let cases = [
        ("list_projects", r#"{"format":"json"}"#),
        (
            "list_projects",
            r#"{"metadata_only":true,"detail":"stats","include_details":true,"limit":0,"offset":-1}"#,
        ),
        (
            "list_projects",
            r#"{"detail":"stats","limit":1,"offset":1,"format":"json"}"#,
        ),
        (
            "list_projects",
            r#"{"include_details":true,"offset":99,"format":"json"}"#,
        ),
        (
            "index_status",
            r#"{"project":"alpha","verbose":true,"diagnostics":"summary","format":"json"}"#,
        ),
        (
            "list_projects",
            r#"{"include_details":true,"offset":2,"limit":501,"format":"json"}"#,
        ),
    ];
    let flag_cases: &[(&[&str], usize)] = &[
        (
            &[
                "list_projects",
                "--include-details=yes",
                "--metadata_only=",
                "--limit",
                "+1",
                "--offset=1",
                "--offset",
                "-1",
                "--format=json",
                "--",
                "ignored",
            ],
            2,
        ),
        (
            &[
                "index_status",
                "--project",
                "alpha",
                "--verbose",
                "--diagnostics=summary",
                "--format",
                "json",
            ],
            4,
        ),
    ];
    let run_all = |bin: &Path| {
        let outputs = cases.map(|(tool, args)| {
            run_in(bin, &scratch, &["cli", "--quiet", tool, args])
        });
        for &(flags, index) in flag_cases {
            let mut args = vec!["cli", "--quiet"];
            args.extend_from_slice(flags);
            let output = run_in(bin, &scratch, &args);
            let expected = &outputs[index];
            assert_eq!(
                (output.status.code(), &output.stdout, &output.stderr),
                (expected.status.code(), &expected.stdout, &expected.stderr),
                "{flags:?}",
            );
        }
        let stop = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(stop.status.success(), "{stop:?}");
        outputs
    };
    let c = run_all(&c_binary());
    let rust = run_all(Path::new(MORI));
    for (reference, candidate) in c.iter().zip(&rust) {
        assert!(reference.status.success(), "{reference:?}");
        assert_eq!(
            (
                reference.status.code(),
                &reference.stdout,
                &reference.stderr
            ),
            (
                candidate.status.code(),
                &candidate.stdout,
                &candidate.stderr
            )
        );
    }
    let identity: serde_json::Value =
        serde_json::from_slice(&rust[0].stdout).unwrap();
    assert_eq!(identity["total"], 4);
    assert_eq!(identity["projects"][0]["name"], "alpha");
    let stats: serde_json::Value =
        serde_json::from_slice(&rust[2].stdout).unwrap();
    assert_eq!(stats["projects"][0]["name"], "beta");
    assert_eq!(stats["projects"][0]["nodes"], 3);
    assert_eq!(stats["projects"][0]["edges"], 1);
    assert_eq!(stats["next_offset"], 2);
    let tail: serde_json::Value =
        serde_json::from_slice(&rust[5].stdout).unwrap();
    assert_eq!(tail["limit"], 500);
    assert_eq!(tail["returned"], 2);
    assert_eq!(tail["projects"][0]["nodes"], 2);
    assert_eq!(tail["projects"][1]["root_path"], "/tmp/z-graph-root");
    let status: serde_json::Value =
        serde_json::from_slice(&rust[4].stdout).unwrap();
    assert_eq!(status["status"], "ready");
    assert_eq!(status["root_path"], "/tmp/graph-root");
    assert_eq!(status["indexed_at"], "now");
    assert_eq!(status["nodes"], 2);
    assert_eq!(status["edges"], 1);

    // A readable project with an unreadable count keeps its metadata and
    // reports a table-specific error rather than an empty index.
    rusqlite::Connection::open(cache.join("renamed.db"))
        .unwrap()
        .execute_batch("DROP TABLE edges;")
        .unwrap();
    let args = [
        "cli",
        "--quiet",
        "index_status",
        r#"{"project":"alpha","format":"json"}"#,
    ];
    let c = run_in(&c_binary(), &scratch, &args);
    let stop = run_in(&c_binary(), &scratch, &["daemon", "stop"]);
    assert!(stop.status.success(), "{stop:?}");
    let rust = run_in(Path::new(MORI), &scratch, &args);
    assert_eq!(
        (c.status.code(), &c.stdout, &c.stderr),
        (rust.status.code(), &rust.stdout, &rust.stderr)
    );
    let failed: serde_json::Value =
        serde_json::from_slice(&rust.stdout).unwrap();
    assert_eq!(failed["status"], "error");
    assert_eq!(failed["indexed_at"], "now");
    assert!(
        failed["hint"]
            .as_str()
            .unwrap()
            .contains("The edges table could not be read")
    );
}

#[test]
fn project_page_normalizes_root_bytes_in_both_formats() {
    let scratch = Scratch::new("project-bytes");
    let db = Connection::open(scratch.0.join("cache/bytes.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE projects (name TEXT PRIMARY KEY, indexed_at TEXT, root_path TEXT);
         INSERT INTO projects VALUES ('bytes', 'now', CAST(X'2FFF00' AS TEXT));",
    )
    .unwrap();

    let cases = [
        (
            r#"{"format":"json","limit":"bad","offset":-1}"#,
            "@bytes:2fff",
        ),
        (r#"{"metadata_only":true,"detail":"stats"}"#, "@bytes:2fff"),
        (r#"{"format":"json","offset":1}"#, r#""returned":0"#),
    ];
    let run_all = |bin: &Path| {
        let outputs = cases.map(|(query, marker)| {
            let output = run_in(
                bin,
                &scratch,
                &["cli", "--quiet", "list_projects", query],
            );
            assert!(output.status.success(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains(marker));
            (output.stdout, output.stderr)
        });
        let stop = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(stop.status.success(), "{stop:?}");
        outputs
    };
    assert_eq!(run_all(&c_binary()), run_all(Path::new(MORI)));
}

#[test]
fn index_status_preserves_diagnostics_and_freshness_in_both_formats() {
    let scratch = Scratch::new("index-status");
    let repo = scratch.0.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--allow-empty",
        "-qm",
        "fixture",
    ]);

    let db = Connection::open(scratch.0.join("cache/fixture.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE projects (name TEXT PRIMARY KEY, indexed_at TEXT, root_path TEXT);
         CREATE TABLE nodes (project TEXT);
         CREATE TABLE edges (project TEXT);
         CREATE TABLE index_coverage (project TEXT, rel_path TEXT, kind TEXT, detail TEXT);
         CREATE TABLE index_coverage_meta (
             project TEXT, generation TEXT, index_mode TEXT, recorded_at TEXT,
             recording_status TEXT, ignored_files_stored INTEGER, ignored_files_total INTEGER,
             coverage_version INTEGER, hash_records_complete INTEGER,
             unresolved_calls_complete INTEGER
         );
         CREATE TABLE index_checkout (project TEXT, indexed_checkout_sha TEXT);
         INSERT INTO index_coverage_meta VALUES ('fixture', 'now', 'full', 'now', 'complete',
                                                  0, 0, 1, 1, 1);
         INSERT INTO index_checkout VALUES ('fixture', '0000000000000000000000000000000000000000');
         INSERT INTO index_coverage VALUES ('fixture', 'partial.rs', 'parse_partial', '1-2');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO projects VALUES ('fixture', 'now', ?1)",
        [repo.to_str().unwrap()],
    )
    .unwrap();

    let queries = [
        r#"{"project":"fixture","verbose":true,"diagnostics":"full","format":"json"}"#,
        r#"{"project":"fixture","verbose":true,"diagnostics":"summary"}"#,
        r#"{"project":"missing","format":"json"}"#,
    ];
    let run_all = |bin: &Path| {
        let outputs = queries.map(|query| {
            let output = run_in(
                bin,
                &scratch,
                &["cli", "--quiet", "index_status", query],
            );
            (output.status.code(), output.stdout, output.stderr)
        });
        let stop = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(stop.status.success(), "{stop:?}");
        outputs
    };
    let c = run_all(&c_binary());
    let rust = run_all(Path::new(MORI));
    assert_eq!(c, rust);
    assert_eq!(rust[0].0, Some(0));
    let report: serde_json::Value = serde_json::from_slice(&rust[0].1).unwrap();
    assert_eq!(report["status"], "empty");
    assert_eq!(report["freshness"]["verdict"], "stale");
    assert_eq!(report["parse_partial"]["files"][0]["path"], "partial.rs");
    assert_eq!(report["watch"]["watched"], false);
    assert!(
        report["hint"]
            .as_str()
            .unwrap()
            .contains("Project is empty")
    );
}

#[test]
fn unknown_tool_error_matches_c() {
    assert_same(&["cli", "no_such_tool"]);
}

fn run_stdio(bin: &Path, side: &str, args: &[&str], input: &str) -> String {
    let output = run_stdio_in(bin, &Scratch::new(side), args, input);
    assert!(output.status.success(), "{side}: {output:?}");
    String::from_utf8(output.stdout).expect("UTF-8 response")
}

fn run_stdio_in(
    bin: &Path,
    scratch: &Scratch,
    args: &[&str],
    input: &str,
) -> Output {
    let requests = scratch.0.join("requests");
    fs::write(&requests, input).expect("write MCP requests");
    command_in(bin, scratch)
        .args(args)
        .stdin(Stdio::from(
            fs::File::open(requests).expect("open MCP requests"),
        ))
        .output()
        .expect("run MCP server")
}

#[test]
fn mcp_method_dispatch_matches_c() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":\"ping\",\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"resources\",\"method\":\"resources/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"templates\",\"method\":\"resources/templates/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"discover\",\"method\":\"server/discover\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"unknown\",\"method\":\"ping/extra\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"cancel-request\",\"method\":\"notifications/cancelled\"}\n",
        "not-json\n",
    );
    let reference = run_stdio(&c_binary(), "c", &[], input);
    let linked = run_stdio(Path::new(MORI), "rs", &[], input);
    assert_eq!(linked, reference);
    let replies: Vec<serde_json::Value> = linked
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse response"))
        .collect();
    assert_eq!(replies.len(), 8, "{linked}");
    assert_eq!(replies[0]["id"], "ping");
    assert_eq!(replies[0]["result"], serde_json::json!({}));
    // The C envelope uses -1 for a present null ID. A missing ID is silent.
    assert_eq!(replies[1]["id"], -1);
    assert_eq!(replies[1]["result"], serde_json::json!({}));
    assert_eq!(replies[2]["result"]["resources"], serde_json::json!([]));
    assert_eq!(
        replies[3]["result"]["resourceTemplates"],
        serde_json::json!([])
    );
    for (reply, id) in
        replies[4..7]
            .iter()
            .zip(["discover", "unknown", "cancel-request"])
    {
        assert_eq!(reply["id"], id);
        assert_eq!(reply["error"]["code"], -32601);
    }
    assert_eq!(replies[7]["id"], 0);
    assert_eq!(replies[7]["error"]["code"], -32700);
}

/// A daemon serves one cache directory. The refusal also covers a daemon that
/// speaks another protocol, which one build cannot play against itself.
#[test]
fn clients_print_a_daemon_refusal_once() {
    let mori = Path::new(MORI);
    let scratch = Scratch::new("refusal");
    let start = run_in(mori, &scratch, &["daemon", "start"]);
    assert!(start.status.success(), "{start:?}");
    let other = Scratch::new("refusal-other");
    let refused = [&["cli", "list_projects"][..], &[]].map(|args| {
        command_in(mori, &scratch)
            .env("CBM_CACHE_DIR", other.0.join("cache"))
            .args(args)
            .output()
            .unwrap()
    });
    let stop = run_in(mori, &scratch, &["daemon", "stop"]);
    assert!(stop.status.success(), "{stop:?}");

    let refusal = "uses a different cache directory";
    for output in &refused {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.matches(refusal).count(), 1, "{stderr}");
    }
    let reply: serde_json::Value =
        serde_json::from_slice(&refused[1].stdout).unwrap();
    assert_eq!(reply["error"]["code"], -32001);
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains(refusal), "{message}");
}

/// An upgrade can remove the version a daemon runs from. The daemon keeps
/// serving, but it has no binary to start an index worker with.
#[test]
fn indexing_names_a_daemon_whose_binary_is_gone() {
    let mori = Path::new(MORI);
    let scratch = Scratch::new("gone");
    let repo = scratch.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("app.py"), "def app(): return 1\n").unwrap();
    let old = scratch.0.join("mori");
    fs::copy(mori, &old).unwrap();
    let start = run_in(&old, &scratch, &["daemon", "start"]);
    assert!(start.status.success(), "{start:?}");
    fs::remove_file(&old).unwrap();

    let index = run_in(
        mori,
        &scratch,
        &[
            "cli",
            "index_repository",
            "--repo-path",
            repo.to_str().unwrap(),
        ],
    );
    let stop = run_in(mori, &scratch, &["daemon", "stop"]);
    assert!(stop.status.success(), "{stop:?}");

    assert_eq!(index.status.code(), Some(1), "{index:?}");
    let stderr = String::from_utf8_lossy(&index.stderr);
    for part in ["its own binary was removed", "`mori daemon stop`"] {
        assert!(stderr.contains(part), "{part} not in {stderr}");
    }
}

/// An upgrade removed the binary of an open session, and its daemon is gone.
/// The next request needs a new daemon, which that session cannot start.
#[test]
fn session_whose_binary_is_gone_fails_at_once() {
    use std::io::{BufRead, BufReader, Write};

    let scratch = Scratch::new("lost");
    let old = scratch.0.join("mori");
    fs::copy(MORI, &old).unwrap();
    let mut session = command_in(&old, &scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = session.stdin.take().unwrap();
    let mut replies = BufReader::new(session.stdout.take().unwrap());
    let mut reply = String::new();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize"}}"#)
        .unwrap();
    replies.read_line(&mut reply).unwrap();
    assert!(reply.contains("result"), "{reply}");

    fs::remove_file(&old).unwrap();
    let status = run_in(Path::new(MORI), &scratch, &["daemon", "status"]);
    let status = String::from_utf8(status.stdout).unwrap();
    let daemon: libc::pid_t = status
        .lines()
        .find_map(|line| line.trim().strip_prefix("pid: "))
        .and_then(|pid| pid.parse().ok())
        .expect("daemon pid");
    assert_eq!(unsafe { libc::kill(daemon, libc::SIGTERM) }, 0);
    while unsafe { libc::kill(daemon, 0) } == 0 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let asked = std::time::Instant::now();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#)
        .unwrap();
    // A closed input would end the session before it needs a daemon.
    session.wait().unwrap();
    let waited = asked.elapsed();
    drop(input);
    let output = session.wait_with_output().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(waited.as_secs() < 10, "{waited:?}: {stderr}");
    assert!(!output.status.success(), "{output:?}");
    let reason = "its own binary was removed";
    assert_eq!(stderr.matches(reason).count(), 1, "{stderr}");
}

// The frozen registry predates the test impact pause and omits two values its
// handlers accept: scope `symbols` and mode `store`. It also predates the list
// `possible_callers` of trace_path.
fn current_registry(reference: &str) -> String {
    reference
        .replace(
            r#""enum":["files","impact","tests"]"#,
            r#""enum":["files","symbols","impact"]"#,
        )
        .replace(
            r#""enum":["outline","get","update","set_sections","sections"]"#,
            r#""enum":["outline","get","update","store","set_sections","sections"]"#,
        )
        .replace(
            "Rows keep qn/hop with explicit totals, relations, and continuations.",
            "Rows keep qn/hop with totals, relations, and continuations. \
             possible_callers, not in callers_total, come through an interface \
             or base method.",
        )
        .replace(
            "For outbound calls, list OVERRIDE implementations separately as \
             possible callees. Declared CALLS edges remain unchanged.",
            "Outbound: also list OVERRIDE implementations.",
        )
}

#[test]
fn mcp_tools_call_params_and_ids_match_c_through_daemon() {
    // Keep the duplicate keys in the wire input so a JSON map cannot
    // collapse them before the server sees the request.
    let input = [
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize"}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":"missing","method":"tools/call"}"#,
        r#"{"jsonrpc":"2.0","id":"null","method":"tools/call","params":null}"#,
        r#"{"jsonrpc":"2.0","id":"array","method":"tools/call","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":"wrong-name","method":"tools/call","params":{"name":null,"name":"list_projects"}}"#,
        r#"{"jsonrpc":"2.0","id":"no-args","method":"tools/call","params":{"name":"list_projects"}}"#,
        r#"{"jsonrpc":"2.0","id":"null-args","method":"tools/call","params":{"name":"list_projects","arguments":null}}"#,
        r#"{"jsonrpc":"2.0","id":"scalar-args","method":"tools/call","params":{"name":"list_projects","arguments":1}}"#,
        r#"{"jsonrpc":"2.0","id":"duplicate-name","method":"tools/call","params":{"name":"list_projects","name":"unknown","arguments":{"format":"json"}}}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"list_projects","arguments":{"format":"json","format":"tree"},"arguments":{"format":"tree"}}}"#,
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"list_projects"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"9"}}"#,
        r#"{"jsonrpc":"2.0","id":"end","method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":"tools","method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":"prompts","method":"prompts/list"}"#,
        r#"{"jsonrpc":"2.0","id":"prompt","method":"prompts/get","params":{"name":"explore_codebase","arguments":{"project":"payments","question":"How are refunds routed?"}}}"#,
        r#"{"jsonrpc":"2.0","id":"bad-prompt","method":"prompts/get","params":{"name":"explore_codebase","arguments":[]}}"#,
        r#"{"jsonrpc":"2.0","id":"probe","method":"server/discover"}"#,
        r#"{"jsonrpc":"2.0","id":"unknown","method":"unknown"}"#,
        "",
    ]
    .join("\n");

    let forwarded = |bin: &Path, side: &str, rust: bool| {
        let scratch = Scratch::new(side);
        let start = command_in(bin, &scratch)
            .env("CBM_LOG_LEVEL", "debug")
            .args(["daemon", "start"])
            .output()
            .unwrap();
        assert!(start.status.success(), "{start:?}");
        let output = run_stdio_in(bin, &scratch, &[], &input);
        let stop = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(stop.status.success(), "{stop:?}");
        assert!(output.status.success(), "{output:?}");

        let log =
            fs::read_to_string(scratch.0.join("cache/logs/cbm-daemon.log"))
                .unwrap();
        for (method, count) in [
            ("initialize", 1),
            ("tools/call", 9),
            ("tools/list", 1),
            ("prompts/list", 1),
            ("prompts/get", 2),
            ("server/discover", 1),
            ("unknown", 1),
            ("ping", 1),
        ] {
            let event = format!(
                "msg=mcp.dispatch backend=rust method={method} has_id=true"
            );
            assert_eq!(
                log.lines().filter(|line| line.contains(&event)).count(),
                if rust { count } else { 0 },
                "{side}: {method} dispatch count",
            );
        }
        for (method, status) in [("server/discover", "ok"), ("unknown", "error")]
        {
            assert!(log.contains(&format!(
                "msg=mcp.request protocol=jsonrpc method={method} status={status}"
            )));
        }
        assert_eq!(
            log.lines()
                .filter(|line| line.contains(
                    "msg=mcp.request protocol=jsonrpc method=tools/call"
                ))
                .count(),
            9,
            "{side} daemon must handle each request with an ID exactly once",
        );
        assert_eq!(
            log.lines()
                .filter(|line| line
                    .contains("msg=mcp.tools_call.decode backend=rust"))
                .count(),
            if rust { 9 } else { 0 },
            "{side} decoder must handle each request with an ID exactly once",
        );
        output.stdout
    };

    let reference = forwarded(&c_binary(), "c", false);
    let reference =
        current_registry(std::str::from_utf8(&reference).unwrap()).into_bytes();
    let linked = forwarded(Path::new(MORI), "rs", true);
    assert_eq!(linked, reference);
    let replies: Vec<serde_json::Value> = std::str::from_utf8(&linked)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse response"))
        .collect();
    let ids: Vec<_> = replies.iter().map(|reply| reply["id"].clone()).collect();
    assert_eq!(
        ids,
        &serde_json::json!([
            0,
            "missing",
            "null",
            "array",
            "wrong-name",
            "no-args",
            "null-args",
            "scalar-args",
            "duplicate-name",
            9,
            "end",
            "tools",
            "prompts",
            "prompt",
            "bad-prompt",
            "probe",
            "unknown",
        ])
        .as_array()
        .unwrap()[..],
    );
    for reply in &replies[1..5] {
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(
            reply["result"]["structuredContent"]["error"],
            "missing tool name"
        );
    }
    for reply in &replies[5..8] {
        assert_eq!(reply["result"]["isError"], false);
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("projects: 0")
        );
    }
    for reply in &replies[8..10] {
        assert_eq!(
            reply["result"]["structuredContent"]["projects"],
            serde_json::json!([])
        );
    }
    assert!(replies[11]["result"]["tools"].is_array());
    assert!(replies[12]["result"]["prompts"].is_array());
    assert!(
        replies[13]["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("How are refunds routed?")
    );
    assert_eq!(replies[14]["error"]["code"], -32602);
    assert_eq!(replies[15]["error"]["code"], -32601);
    assert_eq!(replies[16]["error"]["code"], -32601);
}

#[test]
#[ignore = "requires the opt-in C worker test seams"]
fn mcp_queued_and_active_cancellation_match_c_through_daemon() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Child;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    struct Frontend(Child);
    impl Drop for Frontend {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    assert_eq!(
        option_env!("TEST_SEAMS"),
        Some("1"),
        "build both binaries with TEST_SEAMS=1 to enable the worker marker"
    );
    let c = c_binary();
    for (id, queued_id) in [(json!(17), json!("17")), (json!("17"), json!(17))] {
        let run = |bin: &Path, side: &str| {
            let scratch = Scratch::new(side);
            let repo = scratch.0.join("repo");
            fs::create_dir(&repo).expect("create test repository");
            fs::write(repo.join("hang_me.py"), "def smoke(): return 1\n")
                .expect("write worker hang fixture");
            let marker = scratch.0.join("worker-descendant.pid");

            // An MCP frontend starts its own isolated daemon. Only the
            // worker spawned for the held index run writes the marker.
            let mut frontend = Frontend(
                command_in(bin, &scratch)
                    .env("CBM_TEST_HANG_ON", "hang_me")
                    .env("CBM_TEST_WORKER_DESCENDANT_PID_FILE", &marker)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("start MCP frontend"),
            );
            let mut stdin = frontend.0.stdin.take().expect("MCP stdin");
            let stdout = frontend.0.stdout.take().expect("MCP stdout");
            let (send, receive) = mpsc::channel();
            let reader = std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });

            let mut request = |message: Value| {
                writeln!(stdin, "{message}").expect("send MCP request");
                stdin.flush().expect("flush MCP stdin");
            };
            let response = || -> Value {
                let line = receive
                    .recv_timeout(Duration::from_secs(20))
                    .expect("wait for MCP response")
                    .expect("read MCP response");
                serde_json::from_str(&line).expect("parse MCP response")
            };

            request(json!({"jsonrpc":"2.0","id":"init","method":"initialize"}));
            let initialized = response();
            assert_eq!(initialized["id"], "init");
            assert!(initialized.get("result").is_some(), "{initialized}");
            request(
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            );
            request(json!({
                "jsonrpc":"2.0", "id":id, "method":"tools/call",
                "params":{"name":"index_repository", "arguments":{"repo_path":repo,"mode":"fast"}},
            }));

            let deadline = Instant::now() + Duration::from_secs(20);
            while !marker.is_file() {
                assert!(
                    Instant::now() < deadline,
                    "{side} worker did not start"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            // The first request is still running. Fill all eight queue
            // slots, then send cancellations for the queued and active IDs.
            request(json!({"jsonrpc":"2.0","id":queued_id,"method":"ping"}));
            for filler in 100..107 {
                request(json!({"jsonrpc":"2.0","id":filler,"method":"ping"}));
            }
            request(json!({
                "jsonrpc":"2.0","method":"notifications/cancelled",
                "params":{"requestId":queued_id},
            }));
            request(json!({
                "jsonrpc":"2.0","method":"notifications/cancelled",
                "params":{"requestId":id},
            }));
            request(json!({"jsonrpc":"2.0","id":"after","method":"ping"}));
            let cancelled = response();
            assert_eq!(cancelled["id"], id);
            assert_eq!(cancelled["error"]["code"], -32800);
            assert!(cancelled.get("result").is_none(), "{cancelled}");
            let queued = response();
            assert_eq!(queued["id"], queued_id);
            assert_eq!(queued["error"]["code"], -32800);
            assert!(queued.get("result").is_none(), "{queued}");
            for filler in 100..107 {
                assert_eq!(
                    response(),
                    json!({"jsonrpc":"2.0","id":filler,"result":{}})
                );
            }
            assert_eq!(
                response(),
                json!({"jsonrpc":"2.0","id":"after","result":{}}),
                "cancellation must leave the session open and have no reply of its own"
            );

            drop(stdin);
            assert!(
                matches!(
                    receive.recv_timeout(Duration::from_secs(20)),
                    Err(RecvTimeoutError::Disconnected)
                ),
                "expected EOF after the ping reply"
            );
            reader.join().expect("join MCP stdout reader");
            assert!(frontend.0.wait().expect("wait for MCP frontend").success());
            [cancelled, queued]
        };

        assert_eq!(run(&c, "c"), run(Path::new(MORI), "rs"));
    }
}

#[test]
fn stdio_mixed_framing_matches_c_after_input_eof() {
    use std::fmt::Write;

    let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"linked-test","version":"1"}}}"#;
    let initialized =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#;
    let mut input = format!(
        "{initialize}\n{initialized}\nContent-Length: {}\r\n\r\n{call}",
        call.len()
    );
    for id in 3..15 {
        writeln!(
            input,
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}"
        )
        .unwrap();
    }
    let reference = run_stdio_in(&c_binary(), &Scratch::new("c"), &[], &input);
    let linked = run_stdio_in(Path::new(MORI), &Scratch::new("rs"), &[], &input);
    assert!(reference.status.success(), "{reference:?}");
    assert!(linked.status.success(), "{linked:?}");
    assert_eq!(linked.stdout, reference.stdout);
    let linked = String::from_utf8(linked.stdout).unwrap();
    let (initialize_response, framed) =
        linked.split_once('\n').expect("newline response");
    assert!(initialize_response.contains("\"id\":1"));
    assert!(initialize_response.contains("\"protocolVersion\":\"2025-06-18\""));
    let (header, bytes) =
        framed.split_once("\r\n\r\n").expect("framed response");
    let length = header
        .strip_prefix("Content-Length: ")
        .unwrap()
        .parse()
        .unwrap();
    let (body, tail) = bytes.split_at(length);
    assert!(body.contains("\"id\":2"));
    assert!(body.contains("projects: 0"));
    let tail_ids: Vec<_> = tail
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["id"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert_eq!(tail_ids, (3..15).collect::<Vec<_>>());
}

#[test]
fn stdio_incomplete_frame_fails_through_frontend_loop() {
    let input = "Content-Length: 20\r\n\r\n{}";
    for bin in [c_binary(), PathBuf::from(MORI)] {
        let output = run_stdio_in(&bin, &Scratch::new("truncated"), &[], input);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    }
}

#[test]
fn initialize_negotiation_and_instructions_match_c() {
    for (args, request, protocol, instruction) in [
        (
            &[][..],
            r#""2024-11-05""#,
            "2024-11-05",
            "Mori is a code knowledge graph",
        ),
        (
            &["--tool-profile=scout"][..],
            r#""9999-01-01""#,
            "2025-11-25",
            "scout tool profile",
        ),
        (
            &["--tool-profile=analysis"][..],
            "null",
            "2025-11-25",
            "analysis tool profile",
        ),
    ] {
        let input = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":\"handshake\",\"method\":\"initialize\",\"params\":{{\"protocolVersion\":{request}}}}}\n"
        );
        let reference = run_stdio(&c_binary(), "c", args, &input);
        let linked = run_stdio(Path::new(MORI), "rs", args, &input);
        assert_eq!(linked, reference);
        let value: serde_json::Value = serde_json::from_str(&linked).unwrap();
        assert_eq!(value["id"], "handshake");
        assert_eq!(value["result"]["protocolVersion"], protocol);
        assert_eq!(value["result"]["serverInfo"]["name"], "mori-graph");
        assert!(
            value["result"]["instructions"]
                .as_str()
                .unwrap()
                .starts_with(instruction)
        );
    }
}

#[test]
fn tools_list_profiles_and_cursor_pages_match_c() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\",\"params\":{\"cursor\":\"0\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/list\",\"params\":{\"cursor\":\"8\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/list\",\"params\":{\"cursor\":\"bogus\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/list\",\"params\":{\"cursor\":null}}\n",
    );
    for (args, count) in [
        (&[][..], 17),
        (&["--tool-profile=analysis"][..], 13),
        (&["--tool-profile=scout"][..], 8),
    ] {
        let reference = run_stdio(&c_binary(), "c", args, input);
        let linked = run_stdio(Path::new(MORI), "rs", args, input);
        assert_eq!(linked, current_registry(&reference));
        let replies: Vec<serde_json::Value> = linked
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 6);
        let full = &replies[1]["result"];
        let tools = full["tools"].as_array().unwrap();
        assert_eq!(tools.len(), count);
        assert!(full.get("nextCursor").is_none());
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == "search_graph")
            .unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["_meta"]["anthropic/alwaysLoad"], true);
        assert_eq!(tool["inputSchema"]["type"], "object");

        let first = &replies[2]["result"];
        assert_eq!(first["tools"].as_array().unwrap(), &tools[..8]);
        assert_eq!(first["nextCursor"].as_str(), (count > 8).then_some("8"));
        let second = &replies[3]["result"];
        assert_eq!(
            second["tools"].as_array().unwrap(),
            &tools[8..count.min(16)]
        );
        assert_eq!(second["nextCursor"].as_str(), (count > 16).then_some("16"));
        for invalid in [&replies[4]["result"], &replies[5]["result"]] {
            assert!(invalid["tools"].as_array().unwrap().is_empty());
            assert!(invalid.get("nextCursor").is_none());
        }
    }
}

/// A small repository with Python and Go calls and an optional gqlgen server.
struct Fixture(PathBuf);

impl Fixture {
    fn new(graphql: bool) -> Self {
        let kind = if graphql { "gql" } else { "cli" };
        let dir =
            PathBuf::from(format!("/tmp/mori-fx{}-{kind}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let common_files = [
            (
                "py/app.py",
                "def helper(x):\n    return x + 1\n\n\ndef run():\n    \
                 return helper(2)\n",
            ),
            (
                "go/calc.go",
                "package calc\n\nfunc Add(a, b int) int {\n\treturn a + b\n\
                 }\n\nfunc Twice(a int) int {\n\treturn Add(a, a)\n}\n",
            ),
            ("go/go.mod", "module example.com/calc\n\ngo 1.22\n"),
        ];
        let graphql_files = [
            (
                "gqlgen.yml",
                "schema:\n  - graphql/**/schema?.graphqls\nresolver:\n  layout: follow-schema\n  dir: server\n",
            ),
            (
                "graphql/nested/deep/schema1.graphqls",
                r#"type Query {
                    value: Int @deprecated(reason: "use \"newValue\"\non a new line")
                    oneOwner: Int
                    duplicate: Int
                    noOwner: Int
                }"#,
            ),
            (
                "server/handlers.go",
                "package server\n\ntype queryResolver struct{}\n\n\
                 func (r *queryResolver) Value() int { return 1 }\n\
                 func (r *queryResolver) Duplicate() int { return 1 }\n",
            ),
            (
                "other/gqlgen.yml",
                "schema:\n  - schema.graphqls\nresolver:\n  layout: follow-schema\n  dir: resolver\n",
            ),
            (
                "other/schema.graphqls",
                "type Query { oneOwner: Int duplicate: Int noOwner: Int }\n",
            ),
            (
                "other/resolver/handlers.go",
                "package resolver\n\ntype queryResolver struct{}\n\n\
                 func (r *queryResolver) OneOwner() int { return 2 }\n\
                 func (r *queryResolver) Duplicate() int { return 2 }\n",
            ),
        ];
        let server_files = if graphql {
            graphql_files.as_slice()
        } else {
            &[]
        };
        for (rel, text) in common_files.iter().chain(server_files) {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().expect("parent"))
                .expect("create fixture dir");
            fs::write(&path, text).expect("write fixture file");
        }
        Fixture(dir)
    }

    fn project(&self) -> String {
        // Project names are the path with `/` turned into `-`.
        self.0
            .to_string_lossy()
            .trim_start_matches('/')
            .replace('/', "-")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn index_fixture(
    bin: &Path,
    scratch: &Scratch,
    repo: &str,
) -> serde_json::Value {
    let index = run_in(
        bin,
        scratch,
        &["cli", "--quiet", "index_repository", "--repo_path", repo],
    );
    assert!(index.status.success(), "index failed: {index:?}");
    let result: serde_json::Value = serde_json::from_slice(&index.stdout)
        .unwrap_or_else(|error| panic!("index response: {error}: {index:?}"));
    assert_eq!(result["status"], "indexed", "{result}");
    assert!(
        result["nodes"].as_u64().is_some_and(|nodes| nodes > 0),
        "{result}"
    );
    result
}

struct Ui(std::process::Child);

impl Drop for Ui {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires an embedded UI build with MORI_WITH_UI=1"]
fn standalone_ui_sigterm_with_full_stderr_pipe() {
    use std::io::{ErrorKind, Read, Write, pipe};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    for level in ["none", "info"] {
        let scratch = Scratch::new("ui-full-stderr");
        let (stderr_reader, mut stderr_writer) = pipe().unwrap();
        let fd = stderr_writer.as_raw_fd();
        // SAFETY: the writer owns this private fd. Restore blocking mode
        // before handing it to the child.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_ne!(flags, -1);
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        for bytes in [&[0; 4096][..], &[0][..]] {
            loop {
                match stderr_writer.write(bytes) {
                    Ok(n) => assert!(n > 0),
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => panic!("could not fill stderr pipe: {err}"),
                }
            }
        }
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let mut ui = Ui(command_in(Path::new(MORI), &scratch)
            .args(["ui", "--port", &addr.port().to_string()])
            .env("CBM_LOG_LEVEL", level)
            .stderr(Stdio::from(stderr_writer))
            .spawn()
            .unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut conn = loop {
            if let Ok(conn) =
                TcpStream::connect_timeout(&addr, Duration::from_millis(100))
            {
                break conn;
            }
            assert!(
                Instant::now() < deadline && ui.0.try_wait().unwrap().is_none(),
                "UI never listened with {level} logging"
            );
            sleep(Duration::from_millis(10));
        };
        // With request logging disabled, verify the worker serves the embedded
        // page. At info level, test startup with no completed request to log.
        if level == "none" {
            conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(
                conn,
                "GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut response = String::new();
            conn.read_to_string(&mut response).unwrap();
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
            assert!(
                headers
                    .contains("\r\nContent-Type: text/html; charset=utf-8\r\n")
            );
            assert!(
                headers.contains(&format!(
                    "\r\nContent-Length: {}\r\n",
                    body.len()
                ))
            );
            assert!(headers.ends_with("\r\nConnection: close"));

            for (request, expected) in [
                (
                    "GET / HTTP/1.1\r\nHost: example.invalid\r\n\r\n".to_owned(),
                    403,
                ),
                (
                    format!(
                        "GET / HTTP/1.1\r\nHost: {addr}\r\nOrigin: null\r\n\r\n"
                    ),
                    403,
                ),
                (
                    format!(
                        "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 1048577\r\n\r\n"
                    ),
                    413,
                ),
                (
                    format!(
                        "POST /api/config HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\r\n"
                    ),
                    404,
                ),
            ] {
                let mut conn =
                    TcpStream::connect_timeout(&addr, Duration::from_secs(1))
                        .unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                conn.write_all(request.as_bytes()).unwrap();
                let mut response = String::new();
                conn.read_to_string(&mut response).unwrap();
                assert!(
                    response.starts_with(&format!("HTTP/1.1 {expected} ")),
                    "{response}"
                );
                assert!(!response.contains("Access-Control-Allow-Origin:"));
            }
        }

        // SAFETY: the child owns this PID and is still running.
        assert_eq!(
            unsafe { libc::kill(ui.0.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = ui.0.try_wait().unwrap() {
                assert!(status.success(), "UI exited with {status}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "UI stuck on full stderr with {level} logging"
            );
            sleep(Duration::from_millis(10));
        }
        assert!(
            TcpStream::connect_timeout(&addr, Duration::from_millis(100))
                .is_err()
        );
        drop(stderr_reader);
    }
}

#[test]
#[ignore = "requires an embedded UI build with MORI_WITH_UI=1"]
fn standalone_ui_signals_cancel_active_reads() {
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    let bin = Path::new(MORI);
    let writer = Scratch::new("ui-index");
    let repo = writer.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("app.py"), "def main(): return 1\n").unwrap();
    let index = index_fixture(bin, &writer, repo.to_str().unwrap());
    let project = index["project"].as_str().unwrap();
    let stopped = run_in(bin, &writer, &["daemon", "stop"]);
    assert!(stopped.status.success(), "{stopped:?}");
    let db_file = format!("{project}.db");
    let graph_db = writer.0.join("cache").join(&db_file);

    let projects = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "list_projects", "arguments": {"format": "json"}}
    })
    .to_string();
    let repo_info = format!("/api/repo-info?project={project}");
    let impact = format!("/api/impact-analysis?project={project}&file=app.py");

    for (signal, method, target, body) in [
        (libc::SIGINT, "POST", "/rpc", projects.as_str()),
        (libc::SIGTERM, "POST", "/rpc", projects.as_str()),
        (libc::SIGTERM, "GET", repo_info.as_str(), ""),
        (libc::SIGTERM, "GET", impact.as_str(), ""),
    ] {
        let scratch = Scratch::new("ui-signal");
        fs::copy(&graph_db, scratch.0.join("cache").join(&db_file)).unwrap();
        let fixture_bin = scratch.0.join("bin");
        fs::create_dir(&fixture_bin).unwrap();
        let git = fixture_bin.join("git");
        fs::write(
            &git,
            r#"#!/bin/sh
[ "$3" = rev-parse ] || [ "$1" = --no-optional-locks ] || exit 2
printf '%s\n' "$$" > "$MORI_TEST_GIT_ENTERED"
exec /bin/sleep 30
"#,
        )
        .unwrap();
        fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
        let entered = scratch.0.join("git-entered");
        let log = scratch.0.join("ui.log");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let mut ui = Ui(command_in(bin, &scratch)
            .args(["ui", "--port", &addr.port().to_string()])
            .env("PATH", &fixture_bin)
            .env("CBM_LOG_LEVEL", "info")
            .env("CBM_LOG_FORMAT", "text")
            .env("TMPDIR", &scratch.0)
            .env("MORI_TEST_GIT_ENTERED", &entered)
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap());

        let log_text = || fs::read_to_string(&log).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut conn = loop {
            if let Ok(conn) = TcpStream::connect(addr) {
                break conn;
            }
            assert!(
                Instant::now() < deadline,
                "UI did not start: {}",
                log_text()
            );
            sleep(Duration::from_millis(10));
        };
        write!(
            conn,
            "{method} {target} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len(),
        )
        .unwrap();
        let git_pid: libc::pid_t = loop {
            if let Some(pid) = fs::read_to_string(&entered)
                .ok()
                .and_then(|marker| marker.trim().parse().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "Git was not entered: {}",
                log_text()
            );
            sleep(Duration::from_millis(10));
        };

        // SAFETY: the child is owned by ui and has not been reaped.
        assert_eq!(unsafe { libc::kill(ui.0.id() as libc::pid_t, signal) }, 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        let status = loop {
            if let Some(status) = ui.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "UI did not cancel: {}",
                log_text()
            );
            sleep(Duration::from_millis(10));
        };
        let logs = log_text();
        assert!(status.success(), "{status}: {logs}");
        if method == "POST" {
            assert!(
                logs.lines().any(|line| line.contains("tool=list_projects")
                    && line.contains("cancelled=true")
                    && line.contains("timed_out=false")),
                "{logs}"
            );
        }
        // SAFETY: signal 0 only probes the child PID recorded by our fixture.
        assert_eq!(unsafe { libc::kill(git_pid, 0) }, -1, "{logs}");
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        assert_eq!(fs::read_dir(scratch.0.join("rt")).unwrap().count(), 0);
    }
}

#[test]
fn trace_ingestion_matches_native_replies_and_stored_observations() {
    use serde_json::{Value, json};

    let fixture = Scratch::new("trace-input");
    let repo = fixture.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(
        repo.join("app.py"),
        "def caller():\n    return callee()\n\ndef callee():\n    return 1\n",
    )
    .unwrap();

    let exercise = |bin: &Path, side: &str| {
        let scratch = Scratch::new(side);
        let index = index_fixture(bin, &scratch, repo.to_str().unwrap());
        let project = index["project"].as_str().unwrap();
        let db = Connection::open_with_flags(
            scratch.0.join("cache").join(format!("{project}.db")),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let symbol_name = |name: &str| {
            db.query_row(
                "SELECT qualified_name FROM nodes WHERE label = 'Function' AND name = ?1",
                [name],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
        };
        let caller = symbol_name("caller");
        let callee = symbol_name("callee");

        let start = command_in(bin, &scratch)
            .args(["daemon", "start"])
            .output()
            .unwrap();
        assert!(start.status.success(), "{start:?}");

        let arguments = json!({
            "project": project,
            "traces": [
                {"path": [&caller, &callee, &caller], "count": 3},
                {"caller": &caller, "callee": &callee, "count": -5},
                {"caller": &caller, "callee": &callee, "count": "8", "path": null},
                {"path": [&caller, "missing", &callee]},
                {"path": [&caller], "caller": &caller, "callee": &callee},
                {"path": [&caller, false]},
                {"path": vec![&caller; 257]},
            ],
        });
        let ingest = run_in(
            bin,
            &scratch,
            &["cli", "--quiet", "ingest_traces", &arguments.to_string()],
        );
        let stop = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(stop.status.success(), "{stop:?}");
        assert!(ingest.status.success(), "{ingest:?}");

        let reply: Value = serde_json::from_slice(&ingest.stdout).unwrap();
        let rows = |sql: &str| {
            let mut query = db.prepare(sql).unwrap();
            query
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|row| serde_json::from_str::<Value>(&row.unwrap()).unwrap())
                .collect::<Vec<_>>()
        };
        let pairs = rows(
            "SELECT json_array(caller_qn, callee_qn, label, count) FROM observed_calls
             ORDER BY caller_qn, callee_qn",
        );
        let paths = rows(
            "SELECT json_array(json(path_json), label, count) FROM observed_paths
             ORDER BY path_json",
        );
        assert_eq!(
            reply,
            json!({
                "status": "stored",
                "label": "unlabeled",
                "pairs_stored": 4,
                "paths_stored": 2,
                "pairs_unmatched": 2,
                "unmatched_sample": ["missing"],
                "malformed": 3,
                "pair_total": 2,
            })
        );
        assert_eq!(
            pairs,
            [
                json!([&callee, &caller, "unlabeled", 3]),
                json!([&caller, &callee, "unlabeled", 5]),
            ],
        );
        assert_eq!(
            paths,
            [
                json!([[&caller, &callee, &caller], "unlabeled", 3]),
                json!([null, "unlabeled", 1]),
            ],
        );
        (reply, pairs, paths)
    };

    assert_eq!(
        exercise(&c_binary(), "trace-c"),
        exercise(Path::new(MORI), "trace-rust"),
    );
}

#[test]
fn scalar_read_flags_match_json_and_c_on_one_cache() {
    let scratch = Scratch::new("scalar-read");
    let repo = scratch.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(
        repo.join("app.py"),
        "def sample():\n    return 'mori_scalar_read'\n",
    )
    .unwrap();
    let c = c_binary();
    let rust = Path::new(MORI);
    let rust_runtime = Scratch::new("scalar-rust");
    // Read calls can start a daemon. Share the graph cache, with one runtime
    // per binary so each call reaches its own implementation.
    let invoke = |bin: &Path, args: &[&str]| {
        let runtime = if bin == rust { &rust_runtime } else { &scratch };
        command_in(bin, runtime)
            .env("CBM_CACHE_DIR", scratch.0.join("cache"))
            .args(args)
            .output()
            .unwrap()
    };
    let index = index_fixture(&c, &scratch, repo.to_str().unwrap());
    let project = index["project"].as_str().expect("indexed project");
    let stop = invoke(&c, &["daemon", "stop"]);
    assert!(stop.status.success(), "{stop:?}");

    let cases = [
        (
            "get_graph_schema",
            vec!["--diagnostics=full", "--limit", "+2", "--limit=1"],
            r#""diagnostics":"full","limit":2,"limit":1"#,
            "node_labels",
        ),
        (
            "get_code_snippet",
            vec![
                "--qualified-name",
                "sample",
                "--source-mode=full",
                "--include-neighbors=",
                "--max-lines=2",
            ],
            r#""qualified_name":"sample","source_mode":"full","include_neighbors":false,"max_lines":2"#,
            "mori_scalar_read",
        ),
        (
            "search_code",
            vec![
                "--pattern=^def sample",
                "--regex",
                "--mode=files",
                "--file-pattern=*.py",
                "--result-limit=1",
            ],
            r#""pattern":"^def sample","regex":true,"mode":"files","file_pattern":"*.py","result_limit":1"#,
            "app.py",
        ),
    ];
    for (tool, flags, raw_options, expected) in cases {
        let mut argv = vec![
            "cli",
            "--quiet",
            tool,
            "--project",
            project,
            "--format=json",
        ];
        argv.extend(flags);
        let json_args = format!(
            r#"{{"project":{},"format":"json",{raw_options}}}"#,
            serde_json::to_string(project).unwrap()
        );
        let reference = invoke(&c, &argv);
        let stdout = String::from_utf8_lossy(&reference.stdout);
        assert!(
            reference.status.success() && stdout.contains(expected),
            "{tool}: {reference:?}"
        );
        let stable_stdout = |output: &Output| {
            if tool != "search_code" {
                return output.stdout.clone();
            }
            let mut result: serde_json::Value =
                serde_json::from_slice(&output.stdout).unwrap();
            let elapsed = result.as_object_mut().unwrap().remove("elapsed_ms");
            assert!(elapsed.is_some_and(|value| value.is_number()));
            serde_json::to_vec(&result).unwrap()
        };
        let expected_stdout = stable_stdout(&reference);
        let json_argv = ["cli", "--quiet", tool, &json_args];
        for bin in [c.as_path(), rust] {
            for args in [argv.as_slice(), &json_argv] {
                let actual = invoke(bin, args);
                assert_eq!(
                    (actual.status, &stable_stdout(&actual), &actual.stderr),
                    (reference.status, &expected_stdout, &reference.stderr),
                    "{bin:?} {args:?}"
                );
            }
        }
    }
    for bin in [c.as_path(), rust] {
        let stop = invoke(bin, &["daemon", "stop"]);
        assert!(stop.status.success(), "{bin:?}: {stop:?}");
    }
}

#[test]
fn exact_path_coverage_verdicts_match_c_on_one_cache() {
    let scratch = Scratch::new("coverage");
    let repo = scratch.0.join("repo");
    fs::create_dir_all(repo.join("nested")).unwrap();
    for path in ["nested/partial.py", "verified.py", "changed.py"] {
        fs::write(repo.join(path), "def sample():\n    return 1\n").unwrap();
    }
    let c = c_binary();
    let index = index_fixture(&c, &scratch, repo.to_str().unwrap());
    let project = index["project"].as_str().expect("indexed project");
    let stop = |bin: &Path| {
        let output = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(output.status.success(), "{output:?}");
    };
    stop(&c);

    // Use one generation for both binaries, with both parse kinds in store
    // order and an ancestor row that applies only without an exact row.
    let db =
        Connection::open(scratch.0.join("cache").join(format!("{project}.db")))
            .unwrap();
    db.execute("DELETE FROM index_coverage WHERE project = ?", [project])
        .unwrap();
    for (path, kind, detail) in [
        ("nested/partial.py", "parse_partial", "1"),
        ("nested/partial.py", "parse_unusable", "1-2"),
        ("nested", "not_indexed_dir", "ignored"),
    ] {
        db.execute(
            "INSERT INTO index_coverage (project, rel_path, kind, detail) VALUES (?, ?, ?, ?)",
            [project, path, kind, detail],
        )
        .unwrap();
    }
    assert_eq!(
        db.execute(
            "UPDATE index_coverage_meta SET recording_status = 'truncated',
             hash_records_complete = 1 WHERE project = ?",
            [project],
        )
        .unwrap(),
        1
    );
    drop(db);
    fs::write(
        repo.join("changed.py"),
        "def changed_source():\n    return 23\n",
    )
    .unwrap();

    let requests = ["json", "tree"].map(|format| {
        serde_json::json!({
            "project": project,
            "paths": ["./nested\\partial.py", "nested/missing.py", "verified.py", "changed.py",
                      "nested/../partial.py", "C:relative.py", "nested/bad\n.py", ".", "", null],
            "scopes": ["./nested//", ".", "/outside", "nested/../scope"],
            "scope_limit": 1, "format": format
        })
        .to_string()
    });
    let read = |bin: &Path| {
        let outputs = requests.each_ref().map(|args| {
            run_in(
                bin,
                &scratch,
                &["cli", "--quiet", "check_index_coverage", args],
            )
        });
        stop(bin);
        outputs
    };
    let reference = read(&c);
    let rust = Path::new(MORI);
    let start = command_in(rust, &scratch)
        .args(["daemon", "start"])
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    let linked = read(rust);
    for (reference, linked) in reference.iter().zip(&linked) {
        assert!(reference.status.success() && linked.status.success());
        assert_eq!(reference.stdout, linked.stdout);
        assert_eq!(reference.stderr, linked.stderr);
    }
    let json: serde_json::Value =
        serde_json::from_slice(&linked[0].stdout).unwrap();
    let paths = json["paths"].as_array().unwrap();
    assert_eq!(paths[0]["path"], "nested/partial.py");
    assert_eq!(paths[0]["status"], "partial");
    assert_eq!(
        paths[0]["recommended_action"],
        "read_ranges_and_verify_scope"
    );
    assert_eq!(paths[1]["status"], "excluded");
    assert_eq!(paths[1]["coverage"][0]["match"], "ancestor");
    assert_eq!(paths[2]["status"], "no_recorded_issue");
    assert_eq!(paths[2]["content_verified"], true);
    assert_eq!(paths[3]["status"], "coverage_unavailable");
    assert_eq!(paths[3]["recommended_action"], "read_source_and_reindex");
    assert_eq!(paths[4]["status"], "outside_project");
    assert_eq!(paths[5]["status"], "outside_project");
    assert_eq!(paths[6]["status"], "invalid_path");
    assert_eq!(paths[7]["status"], "invalid_path");
    assert_eq!(paths[8]["status"], "outside_project");
    assert_eq!(paths[9]["status"], "invalid_path");
    let scopes = json["scopes"].as_array().unwrap();
    assert_eq!(scopes[0]["scope"], "nested");
    assert_eq!(scopes[1]["scope"], ".");
    assert_eq!(scopes[2]["status"], "outside_project");
    assert_eq!(scopes[3]["status"], "outside_project");
}

#[test]
fn snippet_source_windows_match_c_in_cli_and_forwarded_mcp() {
    let scratch = Scratch::new("snippet-window");
    let repo = scratch.0.join("repo");
    fs::create_dir(&repo).unwrap();
    let file = repo.join("app.py");
    let mut source = "class Big:\n    def first(self): return 1\n".to_owned();
    source.push_str(&"    # filler\n".repeat(600));
    source.push_str("    def last(self): return 2\n");
    source.push_str("\ndef over_budget(): return \"");
    source.push_str(&"x".repeat(700));
    source.push_str("\"\n");
    source.push_str("\ndef escaped(): return \"😀\t\x1b\\\\tail\"\n");
    source.push_str("\ndef relay(): return escaped()\n");
    fs::write(&file, &source).unwrap();

    for module in ["left", "right"] {
        fs::write(
            repo.join(format!("{module}.py")),
            "def duplicate():\n    return 1\n",
        )
        .unwrap();
    }

    let c = c_binary();
    let rust = Path::new(MORI);
    // The C reference refuses to start while a daemon without cohort locks is
    // still retiring. Share the graph cache, with one runtime per binary.
    let rust_runtime = Scratch::new("snippet-window-rust");
    let command = |bin: &Path| {
        let runtime = if bin == rust { &rust_runtime } else { &scratch };
        let mut command = command_in(bin, runtime);
        command.env("CBM_CACHE_DIR", scratch.0.join("cache"));
        command
    };
    let index = index_fixture(&c, &scratch, repo.to_str().unwrap());
    let project = index["project"].as_str().unwrap();
    let stop = |bin: &Path| {
        let output = command(bin).args(["daemon", "stop"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    stop(&c);
    let graph = Connection::open_with_flags(
        scratch.0.join("cache").join(format!("{project}.db")),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let qualified_name = |name: &str| -> String {
        graph
            .query_row(
                "SELECT qualified_name FROM nodes WHERE name = ?",
                [name],
                |row| row.get(0),
            )
            .unwrap()
    };
    let big = qualified_name("Big");
    let first = qualified_name("first");
    let over_budget = qualified_name("over_budget");
    let escaped = qualified_name("escaped");
    drop(graph);

    let requests = [
        serde_json::json!({"qualified_name": big}),
        serde_json::json!({"qualified_name": big, "source_mode": "full"}),
        serde_json::json!({
            "qualified_name": big, "source_mode": "full",
            "start_line": 200, "max_lines": 3, "max_output_tokens": 1,
        }),
        serde_json::json!({
            "qualified_name": big, "source_mode": "outline",
            "start_line": 200, "max_lines": 3,
        }),
        serde_json::json!({
            "qualified_name": first, "start_line": 999,
        }),
        serde_json::json!({"qualified_name": "unknown_symbol"}),
        serde_json::json!({
            "qualified_name": over_budget, "max_output_tokens": 200,
        }),
        serde_json::json!({"qualified_name": escaped, "include_neighbors": true}),
        serde_json::json!({"qualified_name": "duplicate"}),
        serde_json::json!({
            "qualified_name": escaped, "format": "tree",
        }),
        serde_json::json!({
            "qualified_name": big, "member_limit": 1, "member_offset": 1,
        }),
    ]
    .map(|mut args| {
        args["project"] = serde_json::json!(project);
        if args.get("format").is_none() {
            args["format"] = serde_json::json!("json");
        }
        args
    });
    let read = |bin: &Path, args: &serde_json::Value| {
        command(bin)
            .args(["cli", "--quiet", "get_code_snippet", &args.to_string()])
            .output()
            .unwrap()
    };
    let assert_parity = |args| {
        let reference = read(&c, args);
        let candidate = read(rust, args);
        assert_eq!(candidate.status.code(), reference.status.code(), "{args}");
        assert_eq!(candidate.stdout, reference.stdout, "{args}");
        assert_eq!(candidate.stderr, reference.stderr, "{args}");
        candidate
    };
    let responses = requests.each_ref().map(assert_parity);
    let json = |output: &Output| -> serde_json::Value {
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    assert_eq!(json(&responses[0])["source_mode"], "outline");
    let full = json(&responses[1]);
    assert_eq!(full["end_line"], 500);
    assert_eq!(full["next_start_line"], 501);
    assert_eq!(full["content_verified"], true);
    let page = json(&responses[2]);
    assert_eq!(page["start_line"], 200);
    assert_eq!(page["end_line"], 202);
    assert_eq!(page["next_start_line"], 203);
    assert_eq!(json(&responses[3])["start_line"], 1);
    let one_line = json(&responses[4]);
    assert_eq!(one_line["start_line"], one_line["end_line"]);
    assert!(
        String::from_utf8_lossy(&responses[5].stderr)
            .contains("symbol not found")
            || String::from_utf8_lossy(&responses[5].stdout)
                .contains("symbol not found")
    );

    let omitted = json(&responses[6]);
    assert_eq!(omitted["source_omitted"], true);
    assert_eq!(omitted["source_lines_returned"], 0);
    assert_eq!(omitted["continuation_requires_higher_budget"], true);
    let escaped = json(&responses[7]);
    assert_eq!(escaped["caller_names"], serde_json::json!(["relay"]));
    let escaped_source = escaped["source"].as_str().unwrap();
    assert!(escaped_source.contains("😀\t\x1b\\\\tail"));
    assert!(
        responses[7]
            .stdout
            .windows(6)
            .any(|part| part == br"\u001B")
    );
    let ambiguous = json(&responses[8]);
    assert_eq!(ambiguous["status"], "ambiguous");
    assert_eq!(ambiguous["suggestions"].as_array().unwrap().len(), 2);
    assert!(String::from_utf8_lossy(&responses[9].stdout).contains("source: |"));
    let outline_page = json(&responses[10]);
    assert_eq!(outline_page["members_returned"], 1);
    assert_eq!(outline_page["members"][0]["label"], "Method");

    // Repeat a successful request through MCP stdio. The debug marker is
    // written by the daemon after Rust assembles the response.
    let startup = command(rust)
        .env("CBM_LOG_LEVEL", "debug")
        .args(["daemon", "start"])
        .output()
        .unwrap();
    assert!(startup.status.success(), "{startup:?}");
    let rpc = scratch.0.join("requests");
    let call = serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "get_code_snippet", "arguments": requests[2]},
    });
    fs::write(
        &rpc,
        format!(
            "{}\n{}\n{call}\n",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"linked-test","version":"1"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        ),
    )
    .unwrap();
    let forwarded = command(rust)
        .stdin(Stdio::from(fs::File::open(rpc).unwrap()))
        .output()
        .unwrap();
    stop(rust);
    assert!(forwarded.status.success(), "{forwarded:?}");
    let reply: serde_json::Value = String::from_utf8(forwarded.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|reply| reply["id"] == 2)
        .unwrap();
    let forwarded_result: serde_json::Value = serde_json::from_str(
        reply["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(forwarded_result, page);
    let log =
        fs::read_to_string(scratch.0.join("cache/logs/cbm-daemon.log")).unwrap();
    assert!(log.lines().any(|line| {
        line.contains("get_code_snippet.response")
            && line.contains("backend=rust")
    }));

    fs::write(&file, format!("# shifted\n{source}")).unwrap();
    let drift = json(&assert_parity(&requests[2]));
    assert_eq!(drift["source_drift"], true);
    assert_eq!(drift["source"], "(source not available)");
}

fn graphql_rows(scratch: &Scratch, project: &str) -> Vec<String> {
    let db = Connection::open_with_flags(
        scratch.0.join("cache").join(format!("{project}.db")),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open fixture graph");
    let mut query = db
        .prepare(
            "SELECT json_array(r.qualified_name, r.name, r.file_path, r.start_line, r.end_line,
                               r.properties, h.qualified_name, h.label, e.properties)
             FROM nodes AS r
             LEFT JOIN edges AS e ON e.target_id = r.id AND e.type = 'HANDLES'
             LEFT JOIN nodes AS h ON h.id = e.source_id
             WHERE r.label = 'Route' AND substr(r.qualified_name, 1, 11) = '__graphql__'
             ORDER BY r.qualified_name, h.qualified_name",
        )
        .expect("prepare GraphQL row query");
    query
        .query_map([], |row| row.get(0))
        .expect("query GraphQL rows")
        .collect::<rusqlite::Result<_>>()
        .expect("read GraphQL rows")
}

#[test]
fn search_code_ranking_reads_call_degrees_in_rust() {
    let scratch = Scratch::new("search-degrees");
    let repo = scratch.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(
        repo.join("app.py"),
        "def alpha():\n    return 'mori_search_needle'\n\n\
         def zeta():\n    return 'mori_search_needle'\n\n\
         def zero():\n    return 'mori_search_needle'\n",
    )
    .unwrap();
    let c = c_binary();
    let rust = Path::new(MORI);
    let index = index_fixture(&c, &scratch, repo.to_str().unwrap());
    let project = index["project"].as_str().unwrap();
    let stop = |bin: &Path| {
        let output = run_in(bin, &scratch, &["daemon", "stop"]);
        assert!(output.status.success(), "{output:?}");
    };
    stop(&c);

    let db =
        Connection::open(scratch.0.join("cache").join(format!("{project}.db")))
            .unwrap();
    let id = |name: &str| -> i64 {
        db.query_row(
            "SELECT id FROM nodes WHERE project = ? AND label = 'Function' AND name = ?",
            [project, name],
            |row| row.get(0),
        )
        .unwrap()
    };
    for (source, target, kind) in
        [("alpha", "zeta", "CALLS"), ("zeta", "zero", "USAGE")]
    {
        db.execute(
            "INSERT INTO edges (project, source_id, target_id, type, properties) \
             VALUES (?1, ?2, ?3, ?4, '{}')",
            rusqlite::params![project, id(source), id(target), kind],
        )
        .unwrap();
    }
    drop(db);

    let read = |bin: &Path, limit: usize| {
        let args = serde_json::json!({"project": project, "pattern": "mori_search_needle",
                                     "format": "json", "result_limit": limit});
        let output = run_in(
            bin,
            &scratch,
            &["cli", "--quiet", "search_code", &args.to_string()],
        );
        assert!(output.status.success(), "{output:?}");
        let mut response: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap();
        response.as_object_mut().unwrap().remove("elapsed_ms");
        response
    };
    let reference = [read(&c, 8), read(&c, 1)];
    stop(&c);
    let start = command_in(rust, &scratch)
        .env("CBM_LOG_LEVEL", "debug")
        .args(["daemon", "start"])
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    let candidate = [read(rust, 8), read(rust, 1)];
    stop(rust);
    assert_eq!(candidate, reference);
    let rows = candidate[0]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for (row, (name, inbound, outbound)) in
        rows.iter()
            .zip([("zeta", 1, 0), ("alpha", 0, 1), ("zero", 0, 0)])
    {
        assert!(
            row[0].as_str().unwrap().ends_with(&format!(".{name}")),
            "{row}"
        );
        assert_eq!(row[6], inbound, "{row}");
        assert_eq!(row[7], outbound, "{row}");
    }
    assert_eq!(candidate[1]["rows"], serde_json::json!([rows[0]]));
    let log =
        fs::read_to_string(scratch.0.join("cache/logs/cbm-daemon.log")).unwrap();
    assert!(log.lines().any(|line| {
        line.contains("search_code.degrees") && line.contains("backend=rust")
    }));
}

#[test]
fn search_code_attributes_hits_like_native() {
    let native_cache = Scratch::new("search-attribution-c");
    let rust_runtime = Scratch::new("search-attribution-rust");
    let repo = native_cache.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(
        repo.join("app.py"),
        "class Outer:
    # attribution_needle
    def inner(self):
        value = 'attribution_needle'
        return 'attribution_needle' + value

def tail():
    return 'attribution_needle'
",
    )
    .unwrap();
    fs::write(repo.join("raw.py"), "# attribution_needle\n").unwrap();

    let c = c_binary();
    let rust = Path::new(MORI);
    let index = index_fixture(&c, &native_cache, repo.to_str().unwrap());
    let project = index["project"].as_str().unwrap();
    let command = |binary: &Path| {
        let scratch = if binary == rust {
            &rust_runtime
        } else {
            &native_cache
        };
        let mut command = command_in(binary, scratch);
        command.env("CBM_CACHE_DIR", native_cache.0.join("cache"));
        command
    };
    let stop = |binary: &Path| {
        let output = command(binary).args(["daemon", "stop"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    stop(&c);
    // Python emits a Module span even for a comment-only file. Keep the
    // indexed path in the scan scope and remove its matchable spans.
    let db = Connection::open(
        native_cache.0.join("cache").join(format!("{project}.db")),
    )
    .unwrap();
    assert!(
        db.execute(
            "UPDATE nodes SET start_line = 0, end_line = 0 WHERE project = ?1 AND file_path = 'raw.py'",
            [project],
        )
        .unwrap()
            > 0
    );
    drop(db);
    let start = command(rust)
        .env("CBM_LOG_LEVEL", "debug")
        .args(["daemon", "start"])
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");

    let read = |binary, args: &serde_json::Value| {
        command(binary)
            .args(["cli", "--quiet", "search_code", &args.to_string()])
            .output()
            .unwrap()
    };
    let normalize = |bytes: &[u8], marker: &str| {
        let mut text = String::from_utf8(bytes.to_vec()).unwrap();
        let start = text.rfind(marker).unwrap() + marker.len();
        let digits =
            text[start..].bytes().take_while(u8::is_ascii_digit).count();
        assert!(digits > 0, "{text}");
        text.replace_range(start..start + digits, "0");
        text
    };
    let cases = [
        (
            serde_json::json!({"format":"json","match_limit":1}),
            Some("\"elapsed_ms\":"),
        ),
        (
            serde_json::json!({"format":"json","mode":"full","result_offset":1,"raw_limit":0}),
            Some("\"elapsed_ms\":"),
        ),
        (serde_json::json!({}), Some("elapsed_ms: ")),
        (
            serde_json::json!({"mode":"files","file_pattern":"*.py"}),
            Some("elapsed_ms: "),
        ),
        (
            serde_json::json!({"format":"json","path_filter":"^missing/"}),
            Some("\"elapsed_ms\":"),
        ),
        (serde_json::json!({"pattern":"(", "regex":true}), None),
    ];
    let replies = cases.map(|(mut args, timing)| {
        args["project"] = serde_json::json!(project);
        if args.get("pattern").is_none() {
            args["pattern"] = serde_json::json!("attribution_needle");
        }
        let reference = read(&c, &args);
        let candidate = read(rust, &args);
        (args, timing, reference, candidate)
    });
    stop(&c);
    stop(rust);
    for (case, (args, timing, reference, candidate)) in
        replies.into_iter().enumerate()
    {
        assert_eq!(candidate.status, reference.status, "{args}");
        assert_eq!(candidate.stderr, reference.stderr, "{args}");
        if let Some(marker) = timing {
            assert!(candidate.status.success(), "{args}: {candidate:?}");
            assert_eq!(
                normalize(&candidate.stdout, marker),
                normalize(&reference.stdout, marker),
                "{args}"
            );
        } else {
            assert_eq!(candidate.stdout, reference.stdout, "{args}");
            assert!(
                String::from_utf8_lossy(&candidate.stdout)
                    .contains("invalid regex")
                    || String::from_utf8_lossy(&candidate.stderr)
                        .contains("invalid regex")
            );
        }
        if case == 0 {
            let result: serde_json::Value =
                serde_json::from_slice(&candidate.stdout).unwrap();
            assert_eq!(result["total_grep_matches"], 5, "{result}");
            assert_eq!(result["raw_match_count"], 1, "{result}");
            let rows = result["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 3, "{result}");
            for (name, label, line, omitted) in [
                ("Outer", "Class", 2, 0),
                ("inner", "Method", 4, 1),
                ("tail", "Function", 8, 0),
            ] {
                let row = rows
                    .iter()
                    .find(|row| {
                        row[0].as_str().unwrap().ends_with(&format!(".{name}"))
                    })
                    .unwrap_or_else(|| panic!("missing {name}: {result}"));
                assert_eq!(row[1], label, "{row}");
                assert_eq!(row[4], serde_json::json!([line]), "{row}");
                assert_eq!(row[5], omitted, "{row}");
            }
        }
    }
    let log =
        fs::read_to_string(native_cache.0.join("cache/logs/cbm-daemon.log"))
            .unwrap();
    assert!(log.lines().any(|line| {
        line.contains("search_code.attribution") && line.contains("backend=rust")
    }));
}

#[test]
fn trace_path_predecessors_match_native_on_ties_cycles_and_pages() {
    let scratch = Scratch::new("trace-c");
    let rust_runtime = Scratch::new("trace-rs");
    let repo = scratch.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("seed.py"), "def seed():\n    return 1\n").unwrap();
    let c = c_binary();
    let rust = Path::new(MORI);
    let index = index_fixture(&c, &scratch, repo.to_str().unwrap());
    let project = index["project"].as_str().unwrap();
    let command = |binary: &Path| {
        let runtime = if binary == rust {
            &rust_runtime
        } else {
            &scratch
        };
        let mut command = command_in(binary, runtime);
        command.env("CBM_CACHE_DIR", scratch.0.join("cache"));
        command
    };
    let stop = |binary: &Path| {
        let output = command(binary).args(["daemon", "stop"]).output().unwrap();
        assert!(output.status.success(), "{binary:?}: {output:?}");
    };
    stop(&c);

    let db =
        Connection::open(scratch.0.join("cache").join(format!("{project}.db")))
            .unwrap();
    db.execute(
        "INSERT INTO projects (name, indexed_at, root_path) VALUES ('upstream', 'fixture', ?1)",
        [repo.to_str().unwrap()],
    )
    .unwrap();
    let node = |owner: &str, name: &str, file: &str| -> i64 {
        db.query_row(
            "INSERT INTO nodes (project, label, name, qualified_name, file_path, start_line, end_line)
             VALUES (?1, 'Function', ?2, ?1 || '.' || ?2, ?3, 1, 2) RETURNING id",
            [owner, name, file],
            |row| row.get(0),
        )
        .unwrap()
    };
    let root = node(project, "root", "src/root.py");
    let left = node(project, "left", "src/left.py");
    let right = node(project, "right", "src/right.py");
    let remote = node("upstream", "remote", "src/remote.py");
    let caller = node(project, "caller", "src/caller.py");
    let hidden = node(project, "hidden", "tests/hidden.py");
    let leaf = node(project, "leaf", "src/leaf.py");
    for (from, to, kind, marker) in [
        (root, left, "DATA_FLOWS", "type_loser"),
        (root, left, "CALLS", "type_winner"),
        (root, right, "CALLS", "right_arm"),
        (right, remote, "CALLS", "id_loser"),
        (left, remote, "CROSS_HTTP_CALLS", "cross_id_winner"),
        (remote, root, "CALLS", "cycle"),
        (caller, root, "CALLS", "direct_caller"),
        (caller, right, "CALLS", "sideways"),
        (root, hidden, "CALLS", "to_test"),
        (hidden, leaf, "CALLS", "from_test"),
    ] {
        let properties = serde_json::json!({
            "args": [{"e": marker}], "strategy": "lsp_fixture", "confidence": 0.9
        });
        db.execute(
            "INSERT INTO edges (project, source_id, target_id, type, properties)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![project, from, to, kind, properties.to_string()],
        )
        .unwrap();
    }
    drop(db);

    let trace = |binary: &Path, args: &serde_json::Value| {
        let output = command(binary)
            .args(["cli", "--quiet", "trace_path", &args.to_string()])
            .output()
            .unwrap();
        assert!(output.status.success(), "{args}: {output:?}");
        (output.stdout, output.stderr)
    };
    let replay = |binary: &Path| {
        let start = command(binary)
            .env("CBM_LOG_LEVEL", "debug")
            .args(["daemon", "start"])
            .output()
            .unwrap();
        assert!(start.status.success(), "{start:?}");
        let mut request = serde_json::json!({
            "project": project, "function_name": "root", "direction": "both",
            "depth": 3, "mode": "data_flow", "include_evidence": true,
            "edge_types": ["CALLS", "DATA_FLOWS", "CROSS_HTTP_CALLS"], "format": "json"
        });
        let mut replies = vec![trace(binary, &request)];
        for (direction, mode) in
            [("inbound", "data_flow"), ("outbound", "cross_service")]
        {
            let text = serde_json::json!({
                "project": project, "function_name": "root", "direction": direction,
                "depth": 3, "mode": mode, "include_evidence": true
            });
            replies.push(trace(binary, &text));
        }
        let mut tight = request.clone();
        tight["max_output_tokens"] = serde_json::json!(128);
        replies.push(trace(binary, &tight));
        let mut plain = request.clone();
        plain["mode"] = serde_json::json!("calls");
        plain["include_evidence"] = serde_json::json!(false);
        replies.push(trace(binary, &plain));
        request["limit"] = serde_json::json!(2);
        for _ in 0..10 {
            let reply = trace(binary, &request);
            let page: serde_json::Value =
                serde_json::from_slice(&reply.0).unwrap();
            replies.push(reply);
            let Some(cursor) = page["next_cursor"].as_str() else {
                stop(binary);
                return replies;
            };
            request["cursor"] = serde_json::json!(cursor);
        }
        stop(binary);
        panic!("trace pages never drained");
    };

    let native = replay(&c);
    let rust = replay(rust);
    assert_eq!(rust, native);
    assert!(rust.len() > 7);
    assert!(String::from_utf8_lossy(&rust[6].0).contains("cross_id_winner"));
    let full: serde_json::Value = serde_json::from_slice(&rust[0].0).unwrap();
    let row = |leg: &str, name: &str| {
        full[leg]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["rows"].as_array().unwrap())
            .find(|row| row[0] == name)
            .unwrap_or_else(|| panic!("missing {leg} row {name}: {full}"))
    };
    for (leg, name, hop, marker) in [
        ("callees", "left", 1, "type_winner"),
        ("callees", "remote", 2, "cross_id_winner"),
        ("callees", "root", 3, "cycle"),
        ("callers", "caller", 1, "direct_caller"),
    ] {
        let row = row(leg, name);
        assert_eq!(row[1], hop, "{row}");
        assert_eq!(row[2], "lsp", "{row}");
        assert_eq!(row[4][0]["e"], marker, "{row}");
    }
    assert_eq!(row("callees", "leaf")[2], serde_json::Value::Null);
    let log =
        fs::read_to_string(scratch.0.join("cache/logs/cbm-daemon.log")).unwrap();
    for backend in ["native", "rust"] {
        for direction in ["inbound", "outbound"] {
            assert!(
                log.lines().any(|line| {
                    line.contains("trace_path.predecessor")
                        && line.contains(&format!("backend={backend}"))
                        && line.contains(&format!("direction={direction}"))
                }),
                "missing {backend} {direction} projection"
            );
        }
    }
}

#[test]
fn index_through_worker_reexec_matches_c() {
    struct QueryDaemon<'a>(&'a Path, &'a Scratch);

    impl Drop for QueryDaemon<'_> {
        fn drop(&mut self) {
            let stop =
                command_in(self.0, self.1).args(["daemon", "stop"]).output();
            if !std::thread::panicking() {
                let stop = stop.expect("stop query daemon");
                assert!(stop.status.success(), "{stop:?}");
            }
        }
    }

    let fixture = Fixture::new(false);
    let project = fixture.project();
    let repo = fixture.0.to_string_lossy().into_owned();
    let sides = [("c", c_binary()), ("rust", PathBuf::from(MORI))];
    let mut results = Vec::new();
    for (side, bin) in &sides {
        let scratch = Scratch::new(side);
        let index = index_fixture(bin, &scratch, &repo);
        let counts = (index["nodes"].as_u64(), index["edges"].as_u64());

        // Keep the cold worker re-exec above. Reuse one private daemon per
        // binary for the 19 reads instead of bootstrapping each CLI call.
        let _daemon = QueryDaemon(bin, &scratch);
        let start = run_in(bin, &scratch, &["daemon", "start"]);
        assert!(start.status.success(), "{start:?}");

        // Raw CLI JSON reaches the daemon as bytes. Building these requests
        // as serde values would normalize negative zero and duplicate keys.
        let schema_negative_zero =
            format!(r#"{{"project":"{project}","limit":-0,"format":"json"}}"#);
        let schema_duplicate = format!(
            r#"{{"project":"{project}","limit":1,"limit":3,"format":"json"}}"#
        );
        let schema_nul = format!(
            r#"{{"project":"{project}","diagnostics":"full\u0000suffix","format":"json"}}"#
        );
        let outline_page = serde_json::json!({
            "project": project, "file_path": "./py//app.py", "labels": ["Function"],
            "limit": 1, "offset": 1, "format": "json"
        }).to_string();
        let outline_end = serde_json::json!({
            "project": project, "file_path": "py/app.py", "labels": ["Function"],
            "limit": 1, "offset": 900, "format": "json"
        })
        .to_string();
        let search_page = serde_json::json!({
            "project": project, "name_pattern": "^h", "label": "Function",
            "limit": 1, "offset": 1, "format": "json"
        })
        .to_string();
        let search_path = serde_json::json!({
            "project": project, "qn_pattern": r"\.helper$", "file_pattern": "**/app.py",
            "max_output_tokens": 128
        }).to_string();
        let ranked_search = serde_json::json!({
            "project": project, "query": "helper", "format": "json"
        })
        .to_string();
        let ranked_page = serde_json::json!({
            "project": project, "query": "helper", "file_pattern": "**/app.py",
            "label": "Function", "limit": 1, "offset": 1, "max_output_tokens": 128
        })
        .to_string();
        let no_rank_tokens = serde_json::json!({
            "project": project, "query": "!!!", "name_pattern": "^h", "format": "json"
        })
        .to_string();
        let search_invalid = serde_json::json!({
            "project": project, "name_pattern": "["
        })
        .to_string();
        let queries: Vec<Output> = [
            vec![
                "cli",
                "search_graph",
                "--project",
                &project,
                "--name-pattern",
                "^(Add|Twice|helper|run)$",
                "--format",
                "json",
            ],
            vec![
                "cli",
                "trace_path",
                "--project",
                &project,
                "--function-name",
                "Add",
                "--direction",
                "inbound",
            ],
            vec![
                "cli",
                "trace_path",
                "--project",
                &project,
                "--function-name",
                "helper",
                "--direction",
                "inbound",
            ],
            vec!["cli", "get_graph_schema", "--project", &project],
            vec!["cli", "--quiet", "get_graph_schema", &schema_negative_zero],
            vec!["cli", "--quiet", "get_graph_schema", &schema_duplicate],
            vec!["cli", "--quiet", "get_graph_schema", &schema_nul],
            vec![
                "cli",
                "get_graph_schema",
                "--project",
                &project,
                "--format",
                "json",
                "--diagnostics",
                "full",
                "--limit",
                "4",
                "--offset",
                "1",
            ],
            vec![
                "cli",
                "get_graph_schema",
                "--project",
                &project,
                "--limit",
                "1",
                "--offset",
                "9999",
            ],
            vec![
                "cli",
                "get_file_outline",
                "--project",
                &project,
                "--file-path",
                "py/app.py",
            ],
            vec!["cli", "get_file_outline", &outline_page],
            vec!["cli", "get_file_outline", &outline_end],
            vec!["cli", "search_graph", &search_page],
            vec!["cli", "search_graph", &search_path],
            vec!["cli", "search_graph", &ranked_search],
            vec!["cli", "search_graph", &ranked_page],
            vec!["cli", "search_graph", &no_rank_tokens],
            vec![
                "cli",
                "query_graph",
                "--project",
                &project,
                "--query",
                "MATCH (f:Function)-[:CALLS]->(g:Function) WHERE f.name = 'Twice' RETURN g.name",
                "--max-rows=+7",
                "--max_rows",
                "4",
                "--offset",
                "0",
                "--",
                "ignored",
            ],
        ]
        .iter()
        .map(|args| {
            let output = run_in(bin, &scratch, args);
            if args.last().copied() == Some(ranked_search.as_str()) {
                let ranked: serde_json::Value = serde_json::from_slice(&output.stdout)
                    .unwrap_or_else(|error| panic!("ranked response: {error}: {output:?}"));
                assert_eq!(ranked["search_mode"], "bm25", "{ranked}");
                assert!(
                    ranked["returned"].as_u64().is_some_and(|count| count > 0),
                    "{ranked}"
                );
            }
            output
        })
        .collect();
        let invalid =
            run_in(bin, &scratch, &["cli", "search_graph", &search_invalid]);
        assert!(!invalid.status.success(), "{invalid:?}");
        results.push((counts, queries, invalid));
    }
    let [
        (c_counts, c_queries, c_invalid),
        (rust_counts, rust_queries, rust_invalid),
    ] = results.as_slice()
    else {
        panic!("expected C and Rust index results");
    };
    assert_eq!(c_counts, rust_counts, "node and edge counts differ");
    for (c_out, rust_out) in c_queries.iter().zip(rust_queries) {
        assert!(c_out.status.success(), "{c_out:?}");
        assert_eq!(
            (c_out.status.code(), &c_out.stdout, &c_out.stderr),
            (rust_out.status.code(), &rust_out.stdout, &rust_out.stderr),
            "query output differs\nC: {c_out:?}\nRust: {rust_out:?}"
        );
    }
    assert_eq!(c_invalid.stdout, rust_invalid.stdout);
    assert_eq!(c_invalid.stderr, rust_invalid.stderr);
    let trace = String::from_utf8_lossy(&c_queries[1].stdout);
    assert!(trace.contains(".go.Twice"), "Add caller missing: {trace}");
}

fn log_has_graphql_backend(log: &str) -> bool {
    log.lines().any(|line| {
        line.contains("msg=pass.route_nodes.graphql")
            && line.split_ascii_whitespace().any(|kv| kv == "planner=rust")
            && line.split_ascii_whitespace().any(|kv| kv == "writer=rust")
    })
}

#[test]
fn graphql_update_paths_publish_expected_routes() {
    let work = Scratch::new("graphql-repo");
    let repo = work.0.join("repo");
    fs::create_dir_all(repo.join("server")).expect("create resolver directory");
    let repo = fs::canonicalize(repo).expect("resolve repository");
    let project = repo
        .to_string_lossy()
        .trim_start_matches('/')
        .replace('/', "-");
    let repo_path = repo.to_str().expect("UTF-8 repository path");
    for (path, contents) in [
        (
            "gqlgen.yml",
            "schema:\n  - schema.graphqls\nresolver:\n  layout: follow-schema\n  dir: server\n",
        ),
        ("schema.graphqls", "type Query { value: Int }\n"),
        (
            "server/handler.go",
            "package server\ntype queryResolver struct{}\nfunc (q *queryResolver) Value() int { return 1 }\n",
        ),
        ("op.graphql", "query Operation { value }\n"),
        (
            "server/helper.go",
            "package server\nfunc helper() int { return 1 }\n",
        ),
    ] {
        fs::write(repo.join(path), contents).expect("write fixture file");
    }
    let steps = [
        (None, "msg=pipeline.route path=full", 1, true),
        (
            None,
            "msg=incremental.noop reason=semantic_manifest_equal",
            1,
            false,
        ),
        (
            Some(("op.graphql", "query OperationRenamed { value }\n")),
            "msg=incremental.route route=closure_repair",
            1,
            false,
        ),
        (
            Some((
                "server/helper.go",
                "package server\nfunc helper() int { return 2 }\n",
            )),
            "msg=incremental.route route=closure_repair",
            1,
            false,
        ),
        (
            Some((
                "schema.graphqls",
                "type Query { value: Int another: Int }\n",
            )),
            "msg=incremental.force_full",
            2,
            true,
        ),
    ];
    let scratch = Scratch::new("graphql-update");
    let mut worker_logs = std::collections::HashSet::new();
    let mut first_rows = None;
    for (edit, expected, route_count, full) in steps {
        if let Some((path, contents)) = edit {
            fs::write(repo.join(path), contents).expect("edit fixture file");
        }
        index_fixture(Path::new(MORI), &scratch, repo_path);
        let log = fs::read_dir(scratch.0.join("cache/logs"))
            .expect("read worker log directory")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".worker-log-")
            })
            .filter(|entry| worker_logs.insert(entry.path()))
            .map(|entry| {
                fs::read_to_string(entry.path())
                    .expect("read profiled worker log")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains(expected), "did not report {expected}: {log}");
        if full {
            assert!(log.contains("msg=pipeline.route path=full"), "{log}");
            assert!(
                log_has_graphql_backend(&log),
                "Rust planner or writer missing: {log}"
            );
        }
        let rows = graphql_rows(&scratch, &project);
        assert_eq!(rows.len(), route_count);
        assert!(
            rows.iter().any(|row| row.contains("Query.value")
                && row.contains("gqlgen_resolver"))
        );
        if !full {
            assert_eq!(
                first_rows.as_ref(),
                Some(&rows),
                "Route or HANDLES changed"
            );
        } else if route_count == 1 {
            first_rows = Some(rows);
        } else {
            assert!(rows.iter().any(|row| row.contains("Query.another")
                && row.contains("graphql_schema_field")));
        }
    }
}

#[test]
fn graphql_routes_through_worker_reexec() {
    let fixture = Fixture::new(true);
    let project = fixture.project();
    let repo = fixture.0.to_string_lossy().into_owned();
    let scratch = Scratch::new("graphql");
    index_fixture(Path::new(MORI), &scratch, &repo);
    // Profiling preserves the daemon's worker log after a clean exit.
    let logged_implementation = fs::read_dir(scratch.0.join("cache/logs"))
        .expect("read worker log directory")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".worker-log-")
        })
        .any(|entry| {
            fs::read_to_string(entry.path())
                .is_ok_and(|log| log_has_graphql_backend(&log))
        });
    assert!(
        logged_implementation,
        "worker did not report the Rust planner and writer"
    );
    let rows = graphql_rows(&scratch, &project);
    assert_eq!(rows.len(), 4, "expected one handler per GraphQL Route");
    assert!(rows.iter().any(|row| row.contains("newValue")));
    let query = run_in(
        Path::new(MORI),
        &scratch,
        &[
            "cli",
            "query_graph",
            "--project",
            &project,
            "--query",
            "MATCH (h)-[:HANDLES]->(r:Route) WHERE r.qualified_name STARTS WITH '__graphql__Query.' \
             RETURN r.name, h.name, h.label, r.ambiguous, r.file_path ORDER BY r.name",
        ],
    );
    assert!(query.status.success(), "{query:?}");
    let route = String::from_utf8_lossy(&query.stdout);
    for (name, handler, label, schema) in [
        (
            "Query.value",
            "Value",
            "Method",
            "graphql/nested/deep/schema1.graphqls",
        ),
        (
            "Query.oneOwner",
            "OneOwner",
            "Method",
            "other/schema.graphqls",
        ),
        (
            "Query.duplicate",
            "duplicate",
            "Field",
            "graphql/nested/deep/schema1.graphqls",
        ),
        (
            "Query.noOwner",
            "noOwner",
            "Field",
            "graphql/nested/deep/schema1.graphqls",
        ),
    ] {
        assert!(
            route.lines().any(|line| [name, handler, label, schema]
                .iter()
                .all(|value| line.contains(value))),
            "unexpected handler for {name}: {route}"
        );
    }
}
