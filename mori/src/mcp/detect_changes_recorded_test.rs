//! Replays recorded calls of detect_changes. The C handler wrote the responses
//! in `testdata/detect_changes.jsonl`.
//!
//! Each line names the cache directory to serve and the tool arguments. To add
//! calls, append lines without a `result` and run this test with
//! `MORI_RECORD_RESPONSES=1`, which rewrites every response in the file.
//!
//! The calls run on a thread with the 256 KiB stack of a daemon request, over
//! Git repositories with fixed commits and time stamps. The cursors in the
//! responses are therefore the same in every run.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, ptr, thread};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hook_augment::HookServer;

const CALLS: &str = include_str!("testdata/detect_changes.jsonl");
const GRAPHS: &str = include_str!("testdata/detect_changes.sql");
/// The replay runs alone in a child process, because the server reads the
/// cache directory from the environment.
const CHILD: &str = "MORI_REPLAY_DIR";
const RECORD: &str = "MORI_RECORD_RESPONSES";
/// A longer response is recorded by its size, digest and cursors.
const MAX_RECORDED: usize = 2_000;
/// Almost all of the time is waiting for git, so several processes share the
/// calls. One process records them, because a call can use earlier cursors.
const SHARDS: usize = 8;
const SHARD: &str = "MORI_REPLAY_SHARD";
const ROOT: &str = "@ROOT@";
/// Stands for an array of 100,000 levels in the recorded arguments.
const DEEP: &str = "@DEEP@";
/// Stands for the directory whose path is too long for a git command.
const LONG: &str = "@LONG@";
const PATH: &str = "/usr/bin:/bin";
const WRITTEN: u64 = 1_700_000_000;

type CommandHook = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;

unsafe extern "C" {
    fn cbm_mcp_server_new(store_path: *const c_char) -> *mut HookServer;
    fn cbm_mcp_server_free(server: *mut HookServer);
    fn cbm_mcp_server_request_scope_begin(server: *mut HookServer) -> bool;
    fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
    fn cbm_mcp_server_set_command_test_hook(
        server: *mut HookServer,
        hook: CommandHook,
        context: *mut c_void,
    );
    fn cbm_mcp_handle_tool(
        server: *mut HookServer,
        tool: *const c_char,
        arguments: *const c_char,
    ) -> *mut c_char;
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_get_db(store: *mut c_void) -> *mut rusqlite::ffi::sqlite3;
    fn cbm_store_close(store: *mut c_void);
}

#[derive(Deserialize, Serialize)]
struct Call {
    cache: Cache,
    /// `@c@`, `@i@`, `@m@` and `@s@` stand for the last cursor of that stream
    /// in an earlier response.
    args: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
    /// Refuse to start the git command with this number, counted from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refuse: Option<usize>,
    /// Cancel the request before the git command with this number starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel: Option<usize>,
    /// A shell script that runs in place of git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git: Option<String>,
    /// A file with new text for this call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edit: Option<(String, String)>,
    #[serde(default)]
    result: String,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Cache {
    /// Every graph in the SQL file.
    Graphs,
    /// One graph, one corrupt file and one database without its project. The
    /// replies that list the projects then have one order.
    One,
    Empty,
}

fn create_graph(path: &Path, sql: &str) {
    let path = CString::new(path.to_str().expect("UTF-8 path")).unwrap();
    // SAFETY: The path is terminated, the borrowed connection stays open while
    // the store lives, and the store is closed once.
    unsafe {
        let store = cbm_store_open_path(path.as_ptr());
        assert!(!store.is_null(), "open {path:?}");
        Connection::from_handle(cbm_store_get_db(store))
            .expect("borrow the store's connection")
            .execute_batch(sql)
            .expect("fill the graph");
        cbm_store_close(store);
    }
}

/// A repository, and the modification time of the next file. Git compares
/// times in seconds: without a new time, it takes a file of the same size for
/// unchanged.
struct Repo(PathBuf, Cell<u64>);

impl Repo {
    fn new(path: PathBuf, branch: &str) -> Self {
        fs::create_dir_all(&path).unwrap();
        let repo = Self(path, Cell::new(WRITTEN));
        repo.git(&["init", "-q", "--template=", "-b", branch]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    fn write(&self, path: impl AsRef<OsStr>, text: impl AsRef<[u8]>) {
        let time = UNIX_EPOCH + Duration::from_secs(self.1.get());
        self.1.set(self.1.get() + 1);
        write(&self.0.join(path.as_ref()), text.as_ref(), time);
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }
}

fn write(path: &Path, text: &[u8], time: SystemTime) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

/// Go functions of three lines each, the first on line 3.
fn go(functions: &[(&str, &str)]) -> String {
    let mut text = "package main\n".to_owned();
    for (name, body) in functions {
        write!(text, "\nfunc {name}() {{\n\t{body}\n}}\n").unwrap();
    }
    text
}

fn write_app(dir: &Path) {
    let app = Repo::new(dir.join("app"), "main");
    app.write(
        "api/main.go",
        go(&[("main", "Load()"), ("helper", "Save()")]),
    );
    let store = |load: &str| {
        go(&[("Load", load), ("Save", "write()"), ("Close", "end()")])
    };
    app.write("api/store.go", store("read()"));
    app.write("api/old_name.go", go(&[("Legacy", "Close()")]));
    app.write("api/removed.go", go(&[("Removed", "Close()")]));
    app.write("tools/größe.py", "def größe():\n    return 1\n");
    let report = |total: &str| {
        format!(
            "def render():\n    return totals()\n\ndef totals():\n    return {total}\n"
        )
    };
    app.write("tools/report.py", report("1"));
    app.write(
        "tests/report_test.py",
        "def test_render():\n    assert render()\n",
    );
    app.write("docs/with space.md", "# Notes\n\ntext\n");
    app.write("binary.dat", b"\0\x01\x02");
    app.commit("base");
    app.write("api/store.go", store("read(2)"));
    app.commit("load");
    app.git(&["checkout", "-q", "-b", "work"]);
    app.write("tools/report.py", report("2"));
    app.commit("totals");
    app.git(&["branch", "exp-1"]);

    app.write(
        "api/main.go",
        go(&[("main", "Load()"), ("helper", "Save(1)")]),
    );
    app.write("tools/größe.py", "def größe():\n    return 2\n");
    app.write(
        "tests/report_test.py",
        "def test_render():\n    assert render() == 2\n",
    );
    app.write("docs/with space.md", "# Notes\n\nnew text\n");
    app.write("binary.dat", b"\0\x01\x03");
    app.git(&["mv", "api/old_name.go", "api/new_name.go"]);
    fs::remove_file(dir.join("app/api/removed.go")).unwrap();
    app.write("new/deep/util.py", "def util():\n    return größe()\n");
    app.write("new/line\nbreak.py", "def broken():\n    pass\n");
    app.write("new/a, \"b\".py", "x = 1\n");
    app.write("@bytes:odd.txt", "odd\n");
    app.write("@utf8:odd.txt", "odd\n");
    app.write(OsStr::from_bytes(b"new/raw-\xff.py"), "x = 1\n");
    app.write(
        "config/tests.json",
        r#"{"test_impact":{"version":1,"tests":{"test_globs":["api/*"]}}}"#,
    );
    app.write("config/broken.json", "{");
}

/// Repositories that differ in the refs from which the default base comes.
fn write_bases(dir: &Path) {
    let two_commits = |name: &str, branch: &str| {
        let repo = Repo::new(dir.join(name), branch);
        repo.write("a.py", "def a():\n    return 1\n");
        repo.commit("one");
        repo.write("a.py", "def a():\n    return 2\n");
        repo.write("b.py", "def b():\n    return a()\n");
        repo.commit("two");
        repo
    };
    two_commits("clean", "main");
    let trunk = two_commits("trunk", "main");
    trunk.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD~1"]);
    trunk.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    // The name of this ref cannot go into a command.
    let odd = two_commits("odd_ref", "main");
    odd.git(&["update-ref", "refs/remotes/origin/a&b", "HEAD~1"]);
    odd.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/a&b",
    ]);
    let master = two_commits("master", "master");
    master.git(&["checkout", "-q", "-b", "topic"]);
    master.git(&["branch", "-q", "-f", "master", "HEAD~1"]);
    let upstream = two_commits("upstream", "topic");
    upstream.git(&["branch", "shared", "HEAD~1"]);
    upstream.git(&["branch", "-q", "--set-upstream-to=shared"]);
    two_commits("no_base", "topic");
    let orphan = two_commits("orphan", "main");
    orphan.git(&["checkout", "-q", "--orphan", "other"]);
    orphan.git(&["commit", "-q", "-m", "other"]);
    Repo::new(dir.join("unborn"), "main");
    fs::create_dir(dir.join("plain")).unwrap();

    let long = Repo::new(long(dir), "main");
    long.write("a.py", "a\n");
    long.commit("one");
}

fn long(dir: &Path) -> PathBuf {
    (0..5).fold(dir.join("long"), |path, _| path.join("d".repeat(200)))
}

/// Repositories whose changed entries are not plain readable files.
fn write_entries(dir: &Path) {
    let links = Repo::new(dir.join("links"), "main");
    links.write("a.py", "def a():\n    return 1\n");
    links.commit("one");
    links.write("a.py", "def a():\n    return 2\n");
    symlink("a.py", dir.join("links/link.py")).unwrap();

    let nested = Repo::new(dir.join("nested"), "main");
    nested.write("a.py", "a\n");
    nested.commit("one");
    let inner = Repo::new(dir.join("nested/inner"), "main");
    inner.write("b.py", "b\n");
    inner.commit("one");

    let bad_config = Repo::new(dir.join("bad_config"), "main");
    bad_config.write(".codebase-memory.json", "[");
    bad_config.write("a.py", "def a():\n    return 1\n");
    bad_config.commit("one");
    bad_config.write("a.py", "def a():\n    return 2\n");

    let bulk = Repo::new(dir.join("bulk"), "main");
    bulk.commit("one");
    for file in 1..=40 {
        bulk.write(
            format!("src/components/changed/f{file:02}.c"),
            format!("int f{file}(void) {{\n    return {file};\n}}\n"),
        );
    }
    // More hunks than the handler keeps: every definition is then a seed.
    let hunks = Repo::new(dir.join("hunks"), "main");
    let lines = |even: &str| {
        (0..9_000).fold(String::new(), |mut text, line| {
            let line = if line % 2 == 0 { even } else { "same" };
            text.push_str(line);
            text.push('\n');
            text
        })
    };
    hunks.write("many.py", lines("old"));
    hunks.commit("one");
    hunks.write("many.py", lines("new"));
}

struct Interruption {
    server: *mut c_void,
    commands: usize,
    refuse: Option<usize>,
    cancel: Option<usize>,
}

unsafe extern "C" fn on_command(
    context: *mut c_void,
    _command: *const c_char,
) -> bool {
    // SAFETY: The server calls this on the thread that owns the context.
    let state = unsafe { &mut *context.cast::<Interruption>() };
    state.commands += 1;
    if state.cancel == Some(state.commands) {
        // SAFETY: The request that starts the command is active.
        assert!(unsafe { cbm_mcp_server_cancel_active(state.server) });
    }
    state.refuse != Some(state.commands)
}

/// Digest a long response, and hide the test directory.
fn stable(reply: &str, dir: &str) -> String {
    let reply = reply.replace(dir, ROOT);
    if reply.len() <= MAX_RECORDED {
        return reply;
    }
    let mut summary = format!("{} bytes, sha256 ", reply.len());
    for byte in Sha256::digest(&reply) {
        write!(summary, "{byte:02x}").unwrap();
    }
    for token in cursors(&reply) {
        write!(summary, " {token}").unwrap();
    }
    summary
}

fn cursors(reply: &str) -> impl Iterator<Item = &str> {
    reply.match_indices("d1.").filter_map(|(start, _)| {
        let end = |c: char| !c.is_ascii_alphanumeric() && c != '.';
        let token = reply[start..].split(end).next()?;
        (token.split('.').count() == 5).then_some(token)
    })
}

/// Remember the last cursor of each stream.
fn collect_cursors(reply: &str, known: &mut BTreeMap<char, String>) {
    for token in cursors(reply) {
        known.insert(token.as_bytes()[3].into(), token.to_owned());
    }
}

fn run(call: &Call, dir: &Path, cursors: &mut BTreeMap<char, String>) -> String {
    let root = dir.to_str().unwrap();
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let mut args = call.args.replace(ROOT, root).replace(DEEP, &deep);
    for (stream, cursor) in &*cursors {
        args = args.replace(&format!("@{stream}@"), cursor);
    }
    let args = CString::new(args).unwrap();
    // SAFETY: This function owns the server and frees it last. The context of
    // the hook outlives it, and a cancelled scope is still active when the
    // tool runs.
    unsafe {
        let server = cbm_mcp_server_new(ptr::null());
        assert!(!server.is_null());
        let mut interruption = Interruption {
            server: server.cast(),
            commands: 0,
            refuse: call.refuse,
            cancel: call.cancel,
        };
        cbm_mcp_server_set_command_test_hook(
            server,
            on_command,
            (&raw mut interruption).cast(),
        );
        if call.cancelled {
            assert!(cbm_mcp_server_request_scope_begin(server));
            assert!(cbm_mcp_server_cancel_active(server.cast()));
        }
        let reply = cbm_mcp_handle_tool(
            server,
            c"detect_changes".as_ptr(),
            args.as_ptr(),
        );
        assert!(!reply.is_null(), "{}", call.args);
        let text = CStr::from_ptr(reply).to_str().unwrap();
        collect_cursors(text, cursors);
        let result = stable(text, root);
        libc::free(reply.cast());
        cbm_mcp_server_free(server);
        result
    }
}

fn replay(dir: &Path, shard: usize, shards: usize) -> Vec<Call> {
    write_app(dir);
    write_bases(dir);
    write_entries(dir);
    let sql = GRAPHS
        .replace(LONG, long(dir).to_str().unwrap())
        .replace(ROOT, dir.to_str().unwrap());
    for section in sql.split("-- graph: ").skip(1) {
        let (name, sql) = section.split_once('\n').expect("a section body");
        create_graph(&dir.join(format!("graphs/{name}.db")), sql);
        if name == "app" {
            create_graph(&dir.join("one/app.db"), sql);
        }
    }
    create_graph(&dir.join("one/ghost.db"), "");
    fs::write(dir.join("one/broken.db"), "not a database ".repeat(600)).unwrap();
    fs::create_dir(dir.join("fake")).unwrap();
    let fake = dir.join("fake/git");
    // A project without a root path makes git use the working directory.
    env::set_current_dir(dir.join("clean")).unwrap();

    let mut cursors = BTreeMap::new();
    let mut calls: Vec<Call> = CALLS
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let size = calls.len().div_ceil(shards);
    let rest = calls.split_off(calls.len().min(shard * size));
    for earlier in calls {
        collect_cursors(&earlier.result, &mut cursors);
    }
    rest.into_iter()
        .take(size)
        .map(|mut next| {
            let cache = dir.join(match next.cache {
                Cache::Graphs => "graphs",
                Cache::One => "one",
                Cache::Empty => "empty",
            });
            let mut path = PATH.to_owned();
            if let Some(script) = &next.git {
                fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
                fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))
                    .unwrap();
                path = format!("{}/fake:{PATH}", dir.display());
            }
            // SAFETY: This child process runs one test, and no server thread
            // is alive between two calls.
            unsafe {
                env::set_var("CBM_CACHE_DIR", &cache);
                env::set_var("PATH", path);
            }
            let edited = next.edit.as_ref().map(|(path, text)| {
                let path = dir.join(path);
                let before = fs::read(&path).unwrap();
                let time = fs::metadata(&path).unwrap().modified().unwrap();
                write(&path, text.as_bytes(), time);
                (path, before, time)
            });
            let result = run(&next, dir, &mut cursors);
            if let Some((path, before, time)) = edited {
                write(&path, &before, time);
            }
            let logs = fs::read_dir(cache.join("logs"));
            let left = logs.map_or(0, Iterator::count);
            assert_eq!(left, 0, "{} left git output", next.args);
            if env::var_os(RECORD).is_none() {
                assert_eq!(
                    result, next.result,
                    "{} differs from the recorded C response",
                    next.args
                );
            }
            next.result = result;
            next
        })
        .collect()
}

const REPLAY: &str =
    concat!(module_path!(), "::responses_match_the_recorded_c_responses");

#[test]
fn responses_match_the_recorded_c_responses() {
    if let Some(dir) = env::var_os(CHILD) {
        let number = |text: String| text.parse::<usize>().unwrap();
        let shard = env::var(SHARD).ok().map(number);
        let calls = thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let shards = shard.map_or(1, |_| SHARDS);
                replay(Path::new(&dir), shard.unwrap_or(0), shards)
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(!calls.is_empty());
        if shard.is_none() {
            let lines: String = calls
                .iter()
                .map(|call| serde_json::to_string(call).unwrap() + "\n")
                .collect();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../src/mcp/testdata/detect_changes.jsonl");
            fs::write(path, lines).unwrap();
        }
        return;
    }
    if env::var_os(RECORD).is_some() {
        return run_child(REPLAY, None);
    }
    thread::scope(|scope| {
        for shard in 0..SHARDS {
            scope.spawn(move || run_child(REPLAY, Some(shard)));
        }
    });
}

/// C ran a command that was cut at 2,047 bytes. With a root of this length the
/// cut left `-- 2` of `-- 2>/dev/null`, and the reply had no committed changes.
#[test]
fn a_git_command_that_is_too_long_fails() {
    const LENGTH: usize = 1_903;
    if env::var_os(CHILD).is_none() {
        let test =
            concat!(module_path!(), "::a_git_command_that_is_too_long_fails");
        return run_child(test, Some(SHARDS));
    }
    let dir = PathBuf::from(env::var_os(CHILD).unwrap());
    let mut root = dir.join("cut");
    while LENGTH - root.as_os_str().len() > 201 {
        root.push("d".repeat(100));
    }
    root.push("d".repeat(LENGTH - root.as_os_str().len() - 1));
    assert_eq!(root.as_os_str().len(), LENGTH);
    let repo = Repo::new(root.clone(), "main");
    repo.write("core.py", "def core():\n    return 1\n");
    repo.commit("one");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.write("core.py", "def core():\n    return 2\n");
    repo.commit("two");
    repo.write("other.py", "x = 1\n");
    let sql = format!(
        "INSERT INTO projects VALUES ('cut','2026-12-22T16:13:52Z','{}');",
        root.display()
    );
    create_graph(&dir.join("graphs/cut.db"), &sql);
    // SAFETY: This child process runs one test, and no server thread is alive.
    unsafe { env::set_var("CBM_CACHE_DIR", dir.join("graphs")) };
    let call = r#"{"cache":"graphs","args":"{\"project\":\"cut\"}"}"#;
    let call = serde_json::from_str(call).unwrap();
    let reply = run(&call, &dir, &mut BTreeMap::new());
    assert!(
        reply.contains("git diff failed while collecting changed paths"),
        "{reply}"
    );
}

fn run_child(test: &str, shard: Option<usize>) {
    let dir = env::temp_dir().join(format!(
        "mori-detect-changes-{}-{}",
        std::process::id(),
        shard.unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&dir);
    for cache in ["graphs", "one", "empty"] {
        fs::create_dir_all(dir.join(cache)).unwrap();
    }
    let dir = dir.canonicalize().unwrap();
    let (_, test) = test.split_once("::").expect("a crate name");
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", "--nocapture", test])
        .env_clear()
        .env("HOME", &dir)
        .env("PATH", PATH)
        .env("TMPDIR", &dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // The plain directory must not find a repository above it.
        .env("GIT_CEILING_DIRECTORIES", &dir)
        .env(CHILD, &dir);
    match shard {
        Some(shard) => child.env(SHARD, shard.to_string()),
        None => child.env(RECORD, "1"),
    };
    let output = child.output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
