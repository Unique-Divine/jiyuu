//! Replays recorded calls of trace_path and get_code_snippet. The C handlers
//! wrote the responses in `testdata/trace_tools.jsonl`.
//!
//! Each line names the cache directory to serve, the tool and its arguments.
//! The word `NEXT` in the arguments stands for the last cursor a response
//! gave. To add calls, append lines without a `result` and run this test with
//! `MORI_RECORD_RESPONSES=1`, which rewrites every response in the file.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, ptr};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hook_augment::HookServer;

const CALLS: &str = include_str!("testdata/trace_tools.jsonl");
const GRAPHS: &str = include_str!("testdata/trace_tools.sql");
/// The replay runs alone in a child process, because the server reads the
/// cache directory from the environment.
const CHILD: &str = "MORI_REPLAY_DIR";
const RECORD: &str = "MORI_RECORD_RESPONSES";
/// A longer response is recorded by its size and digest.
const MAX_RECORDED: usize = 6_000;

// Other modules declare some of these with their own names for the same C
// types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_server_new(store_path: *const c_char) -> *mut HookServer;
    fn cbm_mcp_server_free(server: *mut HookServer);
    fn cbm_mcp_server_store(server: *mut HookServer) -> *mut c_void;
    fn cbm_mcp_server_set_project(
        server: *mut HookServer,
        project: *const c_char,
    );
    fn cbm_mcp_server_request_scope_begin(server: *mut HookServer) -> bool;
    fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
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
    tool: String,
    args: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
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
    /// An in-memory store that has project calls.
    Embedded,
    /// An in-memory store that has project snips.
    EmbeddedSnips,
    /// An in-memory store that lacks its project.
    Unindexed,
}

/// Fill a store made by C with one section of the SQL file.
///
/// # Safety
/// `store` is a live store.
unsafe fn fill(store: *mut c_void, sql: &str) {
    // SAFETY: The connection stays open while the store lives, and rusqlite
    // does not close a borrowed handle.
    let db = unsafe { Connection::from_handle(cbm_store_get_db(store)) }
        .expect("borrow the store's connection");
    db.execute_batch(sql).expect("fill the graph");
}

fn create(path: &Path, sql: &str) {
    let path = CString::new(path.to_str().expect("UTF-8 path")).unwrap();
    // SAFETY: The path is terminated, and the store is closed once.
    unsafe {
        let store = cbm_store_open_path(path.as_ptr());
        assert!(!store.is_null(), "open {path:?}");
        fill(store, sql);
        cbm_store_close(store);
    }
}

/// The SQL of each graph, by the name in its `-- graph: NAME` line.
fn graphs() -> BTreeMap<&'static str, &'static str> {
    GRAPHS
        .split("-- graph: ")
        .skip(1)
        .map(|section| section.split_once('\n').expect("a section body"))
        .collect()
}

/// Write the source files of graph snips below `root` and return the SQL that
/// records their hashes. The time stamps in the rows are never current.
fn write_sources(root: &Path) -> String {
    let lines = |count: usize| -> Vec<u8> {
        (1..=count)
            .flat_map(|line| format!("    line_{line} = {line}\n").into_bytes())
            .collect()
    };
    let long = format!("a = 1\nb = \"{}\"\nc = 3\n", "é".repeat(9_000));
    let app = "import os\ndef alpha(x):\n\tprint(\"größe\", x)\n    return x\n\n\
               def beta():\n    # c:\\dir \u{1b}[0m\n    alpha(1)\n    return 2\n";
    let files: [(&str, Vec<u8>, bool); 12] = [
        ("src/app.py", app.into(), true),
        (
            "src/crlf.c",
            b"int crlf(void) {\r\n  return 1;\r\n}".into(),
            true,
        ),
        (
            "src/drift.py",
            b"# moved\ndef drift():\n    pass\n".into(),
            false,
        ),
        (
            "src/loose.py",
            b"\n\xefdef loose():\n    pass\n".into(),
            false,
        ),
        ("src/big.py", lines(700), true),
        (
            "src/nul.py",
            b"a = 1\nb\0c = 2\n\xff\xfe = 3\n".into(),
            true,
        ),
        ("src/long.py", long.into(), true),
        ("src/dirty.py", b"def dirty(:\n    pass\n".into(), true),
        ("src/clipped.py", b"def clipped():\n    pass\n".into(), true),
        ("README.md", b"# Usage\n\nCall `alpha`.\n".into(), true),
        ("doc/manual.PDF", b"%PDF-1.7".into(), true),
        ("../outside.py", b"secret = 1\nsecret = 2\n".into(), true),
    ];
    let mut sql = String::new();
    for (path, bytes, current) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, &bytes).unwrap();
        if path != "src/loose.py" {
            let indexed: &[u8] = if current { &bytes } else { b"" };
            writeln!(
                sql,
                "INSERT INTO file_hashes VALUES ('snips','{path}','{}',0,0);",
                digest(indexed)
            )
            .unwrap();
        }
    }
    sql
}

fn digest(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in Sha256::digest(bytes) {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn call(server: *mut HookServer, tool: &str, args: &str) -> String {
    let tool = CString::new(tool).unwrap();
    let args = CString::new(args).unwrap();
    // SAFETY: The server is live and returns one malloc'd reply.
    unsafe {
        let reply = cbm_mcp_handle_tool(server, tool.as_ptr(), args.as_ptr());
        assert!(!reply.is_null(), "{tool:?} {args:?}");
        let text = CStr::from_ptr(reply).to_str().unwrap().to_owned();
        libc::free(reply.cast());
        sort_projects(&text)
    }
}

/// Sort each list of indexed projects. It has the order of the directory, which
/// differs between file systems.
fn sort_projects(reply: &str) -> String {
    let mut parts = reply.split("available_projects");
    let mut sorted = parts.next().unwrap().to_owned();
    for part in parts {
        let (start, rest) = part.split_once('[').expect("a list");
        let (list, end) = rest.split_once(']').expect("the end of the list");
        let mut names: Vec<_> = list.split(',').collect();
        names.sort_unstable();
        let names = names.join(",");
        write!(sorted, "available_projects{start}[{names}]{end}").unwrap();
    }
    sorted
}

/// The cursor of the next page, from a JSON or a tree response.
fn next_cursor(reply: &str) -> Option<String> {
    // Raw argument text can make a response invalid JSON.
    let reply: serde_json::Value = serde_json::from_str(reply).ok()?;
    if let Some(cursor) = reply["structuredContent"]["next_cursor"].as_str() {
        return Some(cursor.to_owned());
    }
    reply["content"][0]["text"]
        .as_str()?
        .lines()
        .find_map(|line| line.strip_prefix("next: "))
        .map(|cursor| cursor.trim_matches('"').to_owned())
}

#[path = "server_recorded_test.rs"]
mod server_recorded_test;

fn replay(dir: &Path) -> Vec<Call> {
    let mut graphs = graphs();
    let snips =
        graphs["snips"].to_owned() + &write_sources(&dir.join("sources"));
    graphs.insert("snips", &snips);
    for (name, sql) in &graphs {
        create(&dir.join(format!("graphs/{name}.db")), sql);
    }
    create(&dir.join("one/calls.db"), graphs["calls"]);
    create(&dir.join("one/ghost.db"), "");
    fs::write(dir.join("one/broken.db"), "not a database ".repeat(600)).unwrap();

    let mut cursor = String::new();
    CALLS
        .lines()
        .map(|line| {
            let mut next: Call = serde_json::from_str(line).unwrap();
            let (cache, embedded) = match next.cache {
                Cache::Graphs => ("graphs", None),
                Cache::One => ("one", None),
                Cache::Empty => ("empty", None),
                Cache::Embedded => ("empty", Some(("calls", c"calls"))),
                Cache::EmbeddedSnips => ("empty", Some(("snips", c"snips"))),
                Cache::Unindexed => ("empty", Some(("calls", c"missing"))),
            };
            // SAFETY: This child process runs one test, and no server thread
            // is alive between two calls.
            unsafe { env::set_var("CBM_CACHE_DIR", dir.join(cache)) };
            let args = next.args.replace("NEXT", &cursor);
            // SAFETY: This loop owns the server, and the cancelled scope is
            // still active when the tool runs.
            let reply = unsafe {
                let server = cbm_mcp_server_new(ptr::null());
                assert!(!server.is_null());
                if let Some((graph, project)) = embedded {
                    fill(cbm_mcp_server_store(server), graphs[graph]);
                    cbm_mcp_server_set_project(server, project.as_ptr());
                }
                if next.cancelled {
                    assert!(cbm_mcp_server_request_scope_begin(server));
                    assert!(cbm_mcp_server_cancel_active(server.cast()));
                }
                let reply = call(server, &next.tool, &args);
                cbm_mcp_server_free(server);
                reply
            };
            if let Some(next) = next_cursor(&reply) {
                cursor = next;
            }
            let result = if reply.len() <= MAX_RECORDED {
                reply
            } else {
                let digest = digest(reply.as_bytes());
                format!("{} bytes, sha256 {digest}", reply.len())
            };
            if env::var_os(RECORD).is_none() {
                assert_eq!(
                    result, next.result,
                    "{} {} differs from the recorded C response",
                    next.tool, next.args
                );
            }
            next.result = result;
            next
        })
        .collect()
}

#[test]
fn responses_match_the_recorded_c_responses() {
    if let Some(dir) = env::var_os(CHILD) {
        server_recorded_test::replay(Path::new(&dir));
        let calls = replay(Path::new(&dir));
        assert!(!calls.is_empty());
        if env::var_os(RECORD).is_some() {
            let lines: String = calls
                .iter()
                .map(|call| serde_json::to_string(call).unwrap() + "\n")
                .collect();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../src/mcp/testdata/trace_tools.jsonl");
            fs::write(path, lines).unwrap();
        }
        return;
    }
    let dir =
        env::temp_dir().join(format!("mori-trace-tools-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for cache in ["graphs", "one", "empty"] {
        fs::create_dir_all(dir.join(cache)).unwrap();
    }
    let test =
        concat!(module_path!(), "::responses_match_the_recorded_c_responses");
    let (_, test) = test.split_once("::").expect("a crate name");
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", "--nocapture", test])
        .env_clear()
        .current_dir(&dir)
        .env("HOME", &dir)
        .env("TMPDIR", &dir)
        .env(CHILD, &dir);
    if let Some(record) = env::var_os(RECORD) {
        child.env(RECORD, record);
    }
    let output = child.output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
