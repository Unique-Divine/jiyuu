//! The test_cli.c cases for the POSIX hook deadline and its breadcrumb log.
//! The Windows path arms a fixed timer, reads no environment and keeps no
//! log.
//!
//! Each `hook-augment` run is a child copy of the test program, where the C
//! tests forked.

use super::test_support::{
    HOOK_CHILD_MARKER, isolated, run_hook_if_child, scratch_root, spawn_hook,
};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// The old code built the log path in a buffer of this size.
const PATH_CAP: usize = 1024;

// C: cli_hook_deadline_ignores_an_unreadable_value
#[test]
fn deadline_ignores_an_unreadable_value() {
    const DEFAULT: i32 = 2000;
    isolated(|_| {
        let deadline = |value: Option<&str>| {
            // SAFETY: this child runs one test on one test thread, so no
            // other thread reads the environment during the change.
            unsafe {
                match value {
                    Some(value) => {
                        std::env::set_var("CBM_HOOK_DEADLINE_MS", value)
                    }
                    None => std::env::remove_var("CBM_HOOK_DEADLINE_MS"),
                }
            }
            super::deadline_ms()
        };
        // A good value is used, so a failure below is about the unreadable
        // case.
        assert_eq!(deadline(Some("1234")), 1234);
        assert_eq!(deadline(None), DEFAULT);

        // Unreadable text gets the default, never the floor.
        for unreadable in ["abc", "2000ms", " 2000", "2000 ", "", "1e3"] {
            assert_eq!(deadline(Some(unreadable)), DEFAULT, "{unreadable:?}");
        }

        // Both clamps hold for values that do read.
        assert_eq!(deadline(Some("1")), 50);
        assert_eq!(deadline(Some("999999")), 10_000);
    });
}

// C: cli_hook_augment_deadline_breadcrumb_issue858
#[test]
fn deadline_breadcrumb_issue858() {
    run_hook_if_child();
    let root = scratch_root();
    let log = root.join("timeouts.log");

    // Stdin is a pipe whose writer stays open and sends nothing, so the
    // read blocks past the 60 ms deadline and the timer must fire.
    let mut child = spawn_hook(
        &[
            ("CBM_HOOK_DEADLINE_MS", OsStr::new("60")),
            ("CBM_HOOK_TIMEOUT_LOG", log.as_os_str()),
        ],
        Stdio::piped(),
    );
    let stdin = child.stdin.take();
    // Never hang the suite if the deadline does not fire.
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    drop(stdin);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = std::fs::read_to_string(&log);
    let _ = std::fs::remove_dir_all(&root);

    // The deadline fired as a clean exit 0: fail-open, no signal.
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains(HOOK_CHILD_MARKER), "{stderr}");
    // It is announced in the timeouts log and on stderr, each naming the
    // deadline and the setting.
    let line = line.expect("a timeout breadcrumb in the log");
    for text in [line.lines().next().unwrap_or_default(), &stderr] {
        assert!(text.contains("deadline_exceeded"), "{text}");
        assert!(text.contains("CBM_HOOK_DEADLINE_MS"), "{text}");
    }
}

/// Exit code of `hook-augment` run with HOME = `home` and CBM_CACHE_DIR =
/// `cache_dir` (unset when `None`) on a Bash payload that is no search: the
/// deadline is armed, which opens the log, then the hook passes through.
fn run_hook(home: &Path, cache_dir: Option<&Path>) -> Option<i32> {
    const PAYLOAD: &[u8] = br#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
    let mut envs = vec![("HOME", home.as_os_str())];
    if let Some(cache_dir) = cache_dir {
        envs.push(("CBM_CACHE_DIR", cache_dir.as_os_str()));
    }
    let mut child = spawn_hook(&envs, Stdio::piped());
    let mut stdin = child.stdin.take().expect("a piped stdin");
    stdin.write_all(PAYLOAD).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(HOOK_CHILD_MARKER), "{stderr}");
    output.status.code()
}

/// `<root>/hhh…/hhh…` of exactly `len` bytes, every component short of
/// NAME_MAX. `None` when it cannot be built.
fn long_dir(root: &Path, len: usize) -> Option<PathBuf> {
    const SEGMENT: usize = 200;
    let mut path = root.to_str()?.to_owned();
    if path.len() >= len || len >= PATH_CAP {
        return None;
    }
    while path.len() < len {
        path.push('/');
        let segment = SEGMENT.min(len - path.len());
        path.push_str(&"h".repeat(segment));
    }
    (!path.ends_with('/')).then(|| PathBuf::from(path))
}

/// The first `PATH_CAP - 1` bytes of `<base>/<suffix>`: the name the old
/// unchecked buffer cut that path down to.
fn cut_name(base: &Path, suffix: &str) -> PathBuf {
    let full = format!("{}/{suffix}", base.display());
    PathBuf::from(&full[..full.len().min(PATH_CAP - 1)])
}

/// Entries under `dir` that are neither `keep_a`, `keep_b` nor one of their
/// ancestors: whatever the hook created.
fn strays(dir: &Path, keep_a: &Path, keep_b: Option<&Path>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let child = entry.path();
        if keep_a.starts_with(&child)
            || keep_b.is_some_and(|keep| keep.starts_with(&child))
        {
            if child.is_dir() {
                found.extend(strays(&child, keep_a, keep_b));
            }
        } else {
            found.push(child);
        }
    }
    found
}

// C: cli_hook_augment_log_long_home_creates_no_cut_path
#[test]
fn log_long_home_creates_no_cut_path() {
    run_hook_if_child();
    // "<HOME>/.cache/.../logs" fits 1 KiB, the file name does not.
    const HOME_LEN: usize = 980;
    let root = scratch_root();
    let home = long_dir(&root, HOME_LEN).expect("a long HOME");
    std::fs::create_dir_all(&home).unwrap();
    let cut = cut_name(
        &home,
        ".cache/codebase-memory-mcp/logs/hook-augment-timeouts.log",
    );

    let status = run_hook(&home, None);
    let cut_exists = cut.exists();
    let strays = strays(&root, &home, None);
    let _ = std::fs::remove_dir_all(&root);

    // The hook never fails the host agent's hook call, and nothing is
    // created at a cut path or anywhere else under the root.
    assert_eq!(status, Some(0));
    assert!(!cut_exists, "log opened at the cut-off name");
    assert_eq!(strays, Vec::<PathBuf>::new());
}

// C: cli_hook_augment_log_honours_cache_dir
#[test]
fn log_honours_cache_dir() {
    run_hook_if_child();
    // "<cache>/logs" fits 1 KiB, the file name does not.
    const CACHE_LEN: usize = 1000;
    let root = scratch_root();
    let (home, cache) = (root.join("home"), root.join("cache"));
    let expected = cache.join("logs/hook-augment-timeouts.log");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&cache).unwrap();

    // A configured cache directory holds the log; HOME is left alone.
    let status = run_hook(&home, Some(&cache));
    let in_cache = expected.exists();
    let short_strays = strays(&root, &home, Some(&expected));

    // A cache directory too long for the log path: no log anywhere.
    let long_cache = long_dir(&root, CACHE_LEN).expect("a long cache");
    std::fs::create_dir_all(&long_cache).unwrap();
    let cut = cut_name(&long_cache, "logs/hook-augment-timeouts.log");
    std::fs::remove_dir_all(&home).unwrap();
    std::fs::remove_dir_all(&cache).unwrap();
    std::fs::create_dir(&home).unwrap();
    let long_status = run_hook(&home, Some(&long_cache));
    let cut_exists = cut.exists();
    let long_strays = strays(&root, &home, Some(&long_cache));
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(status, Some(0));
    assert!(in_cache, "no breadcrumb log under CBM_CACHE_DIR/logs");
    assert_eq!(short_strays, Vec::<PathBuf>::new());
    assert_eq!(long_status, Some(0));
    assert!(!cut_exists, "log opened at the cut-off name");
    assert_eq!(long_strays, Vec::<PathBuf>::new());
}

// C: cli_hook_augment_log_default_location_unchanged
#[test]
fn log_default_location_unchanged() {
    run_hook_if_child();
    let root = scratch_root();
    let home = root.join("home");
    let expected =
        home.join(".cache/codebase-memory-mcp/logs/hook-augment-timeouts.log");
    std::fs::create_dir(&home).unwrap();

    let status = run_hook(&home, None);
    let at_default = expected.exists();
    let strays = strays(&root, &expected, None);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(status, Some(0));
    assert!(at_default, "no breadcrumb log at the default location");
    assert_eq!(strays, Vec::<PathBuf>::new());
}
