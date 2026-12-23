//! Replays recorded calls of compare_graphs and get_architecture. The C
//! handlers wrote the responses in `testdata/graph_tools.jsonl`.
//!
//! Each line names the cache directory to serve, the tool and its arguments.
//! To add calls, append lines without a `result` and run this test with
//! `MORI_RECORD_RESPONSES=1`, which rewrites every response in the file.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs, ptr};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hook_augment::HookServer;

const CALLS: &str = include_str!("testdata/graph_tools.jsonl");
const GRAPHS: &str = include_str!("testdata/graph_tools.sql");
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
    /// An in-memory store that has the project.
    Embedded,
    /// An in-memory store that lacks the project.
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

fn call(server: *mut HookServer, call: &Call) -> String {
    let tool = CString::new(call.tool.as_str()).unwrap();
    let args = CString::new(call.args.as_str()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // SAFETY: The server is live and returns one malloc'd reply.
        let reply = unsafe {
            let reply =
                cbm_mcp_handle_tool(server, tool.as_ptr(), args.as_ptr());
            assert!(!reply.is_null(), "{} {}", call.tool, call.args);
            let text = CStr::from_ptr(reply).to_str().unwrap().to_owned();
            libc::free(reply.cast());
            text
        };
        // Aspect system_structure answers "pending" until its worker is done.
        if !reply.contains(r#""structuredContent":{"status":"pending""#) {
            return stable(&reply);
        }
        assert!(Instant::now() < deadline, "{} is still pending", call.args);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Replace the two values of system_structure that change between runs: the
/// generation, which holds the time stamp of the database file, and the time
/// the worker took. Digest a long response.
fn stable(reply: &str) -> String {
    let mut reply = reply.to_owned();
    let parsed: serde_json::Value = serde_json::from_str(&reply).unwrap();
    let content = &parsed["structuredContent"];
    if let (Some(_), Some(token)) =
        (content["status"].as_str(), content["generation"].as_str())
        && !token.is_empty()
    {
        reply = reply.replace(token, "GENERATION");
        let elapsed = &content["result"]["elapsed_ms"];
        for quote in ["\"", "\\\""] {
            let key = format!("{quote}elapsed_ms{quote}:");
            reply =
                reply.replace(&format!("{key}{elapsed}"), &format!("{key}0"));
        }
    }
    if reply.len() <= MAX_RECORDED {
        return reply;
    }
    let digest = Sha256::digest(&reply);
    let mut summary = format!("{} bytes, sha256 ", reply.len());
    for byte in digest {
        write!(summary, "{byte:02x}").unwrap();
    }
    summary
}

fn replay(dir: &Path) -> Vec<Call> {
    let graphs = graphs();
    for (name, sql) in &graphs {
        create(&dir.join(format!("graphs/{name}.db")), sql);
    }
    create(&dir.join("one/app.db"), graphs["app"]);
    create(&dir.join("one/ghost.db"), "");
    fs::write(dir.join("one/broken.db"), "not a database ".repeat(600)).unwrap();

    CALLS
        .lines()
        .map(|line| {
            let mut next: Call = serde_json::from_str(line).unwrap();
            let (cache, embedded) = match next.cache {
                Cache::Graphs => ("graphs", None),
                Cache::One => ("one", None),
                Cache::Empty => ("empty", None),
                Cache::Embedded => ("empty", Some(c"app")),
                Cache::Unindexed => ("empty", Some(c"missing")),
            };
            // SAFETY: This child process runs one test, and no server thread
            // is alive between two calls.
            unsafe { env::set_var("CBM_CACHE_DIR", dir.join(cache)) };
            // SAFETY: This loop owns the server, and the cancelled scope is
            // still active when the tool runs.
            let result = unsafe {
                let server = cbm_mcp_server_new(ptr::null());
                assert!(!server.is_null());
                if let Some(project) = embedded {
                    fill(cbm_mcp_server_store(server), graphs["app"]);
                    cbm_mcp_server_set_project(server, project.as_ptr());
                }
                if next.cancelled {
                    assert!(cbm_mcp_server_request_scope_begin(server));
                    assert!(cbm_mcp_server_cancel_active(server.cast()));
                }
                let result = call(server, &next);
                cbm_mcp_server_free(server);
                result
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
        let calls = replay(Path::new(&dir));
        assert!(!calls.is_empty());
        if env::var_os(RECORD).is_some() {
            let lines: String = calls
                .iter()
                .map(|call| serde_json::to_string(call).unwrap() + "\n")
                .collect();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../src/mcp/testdata/graph_tools.jsonl");
            fs::write(path, lines).unwrap();
        }
        return;
    }
    let dir =
        env::temp_dir().join(format!("mori-graph-tools-{}", std::process::id()));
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
