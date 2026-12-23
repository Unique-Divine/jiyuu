//! Replays recorded calls of search_code. The C handler wrote the responses in
//! `testdata/search_code.jsonl`.
//!
//! Each line names the cache directory to serve and the tool arguments. To add
//! calls, append lines without a `result` and run this test with
//! `MORI_RECORD_RESPONSES=1`, which rewrites every response in the file.
//!
//! The calls run on a thread with the 256 KiB stack of a daemon request.

use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt::Write as _;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, ptr, thread};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hook_augment::HookServer;

const CALLS: &str = include_str!("testdata/search_code.jsonl");
const GRAPHS: &str = include_str!("testdata/search_code.sql");
/// The replay runs alone in a child process, because the server reads the
/// cache directory from the environment.
const CHILD: &str = "MORI_REPLAY_DIR";
const RECORD: &str = "MORI_RECORD_RESPONSES";
/// A longer response is recorded by its size and digest.
const MAX_RECORDED: usize = 6_000;
const ROOT: &str = "@ROOT@";
/// Stands for an array of 100,000 levels in the recorded arguments.
const DEEP: &str = "@DEEP@";

unsafe extern "C" {
    fn cbm_mcp_server_new(store_path: *const c_char) -> *mut HookServer;
    fn cbm_mcp_server_free(server: *mut HookServer);
    fn cbm_mcp_server_request_scope_begin(server: *mut HookServer) -> bool;
    fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
    fn cbm_mcp_server_set_search_output_limit_for_test(
        server: *mut HookServer,
        limit: usize,
    );
    fn cbm_mcp_server_set_search_scan_command_for_test(
        server: *mut HookServer,
        command: *const c_char,
    );
    fn cbm_mcp_server_set_search_scan_timeout_for_test(
        server: *mut HookServer,
        timeout_ms: u64,
        set: bool,
    );
    fn cbm_mcp_server_set_search_scratch_dir_for_test(
        server: *mut HookServer,
        dir: *const c_char,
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
    args: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
    /// Replaces the scan with a shell command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    /// The parent of the scratch directory, below the test directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scratch: Option<String>,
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

fn write_sources(dir: &Path) {
    let write = |path: &str, text: &[u8]| {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "app/api/main.go",
        b"package main // needle\n\nfunc main() {\n\tneedle(1)\n\tneedle(2) // Needle\n}\n\nfunc helper() {\n\tx := \"needle [x] (y) $z\"\n\tuse(x)\n\n}\n// needle after\n",
    );
    write(
        "app/api/handlers/orders.go",
        b"type Orders struct{} // needle\n\n// first needle, then second word\nfunc List() {\n\tneedle()\n\tfoo|needle\n\tneedle\n}\n\nneedle route\nGET /orders needle\n",
    );
    write(
        "app/api/handlers/orders_test.go",
        b"func TestList() {\n\tneedle()\n}\n",
    );
    write(
        "app/tools/größe.py",
        "def größe():\n    return 'needle ü'\n".as_bytes(),
    );
    write(
        "app/docs/with space/notes.md",
        b"# Notes\n\nneedle\n\ntail\n",
    );
    write("app/vendor/lib.go", b"func Vendored() {\n\tneedle()\n}\n");
    write(
        "app/raw.txt",
        b"needle one\n  indented needle\n\nneedle three needle\n@bytes:needle\n@utf8:needle\nneedle, \"quoted\"\\\nlast needle",
    );
    write("app/binary.dat", b"needle\n\0needle\n");
    let mut late = "0123456789\n".repeat(4_000).into_bytes();
    late.extend_from_slice(b"needle kept\nneedle cut\0\nneedle lost\n");
    write("app/late_nul.txt", &late);
    write("app/crlf.txt", b"needle cr\r\nplain\r\nends in needle\r\n");
    let long = format!(
        "{}needle{}\nneedle{}\n{}\n{}",
        "ü€😀".repeat(300),
        "x€".repeat(600),
        "€".repeat(900),
        "needle".repeat(400),
        "€".repeat(341) + "needle",
    );
    write("app/long.txt", long.as_bytes());
    write(
        "app/bytes.txt",
        b"needle \xff\xfe\nneedle \xe2\x82\nneedle caf\xe9 \xed\xa0\x80\n",
    );
    write("app/a:b.txt", b"needle in a colon path\n");
    write("app/a", b"no match here\n");
    write("app/empty.txt", b"");
    let many: String = (1..=900)
        .map(|line| match line % 3 {
            0 => format!("call({line})\n"),
            _ => format!("repeated({line})\n"),
        })
        .collect();
    write("app/many.py", many.as_bytes());
    write("secret/secret.txt", b"needle secret\n");
    symlink("api/main.go", dir.join("app/link.txt")).unwrap();
    symlink("../secret", dir.join("app/outside")).unwrap();
    write("it's/a.go", b"needle\n");
    for (path, lines) in [("bulk/most.txt", 2047), ("bulk/rest.txt", 53)] {
        write(path, "bulk needle\n".repeat(lines).as_bytes());
    }
    fs::write(dir.join("blocker"), "").unwrap();
    fs::create_dir(dir.join("scratch")).unwrap();
}

/// Replace what changes between runs: the test directory and the durations.
/// Digest a long response.
fn stable(reply: &str, dir: &str) -> String {
    let mut reply = reply.replace(dir, ROOT);
    for key in ["elapsed_ms", "scope_ms", "scan_ms", "enrich_ms"] {
        let mut from = 0;
        while let Some(at) = reply[from..].find(key) {
            let rest = &reply[from + at + key.len()..];
            let digits = rest.trim_start_matches(['\\', '"', ':', ' ']);
            let start = reply.len() - digits.len();
            let count = digits.bytes().take_while(u8::is_ascii_digit).count();
            reply.replace_range(start..start + count, "0");
            from = start;
        }
    }
    if reply.len() <= MAX_RECORDED {
        return reply;
    }
    let mut summary = format!("{} bytes, sha256 ", reply.len());
    for byte in Sha256::digest(&reply) {
        write!(summary, "{byte:02x}").unwrap();
    }
    summary
}

fn run(call: &Call, dir: &Path) -> String {
    let text = |text: &str| CString::new(text).unwrap();
    let root = dir.to_str().unwrap();
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let args = text(&call.args.replace(ROOT, root).replace(DEEP, &deep));
    let command = call
        .command
        .as_ref()
        .map(|line| text(&line.replace(ROOT, root)));
    let scratch = dir.join(call.scratch.as_deref().unwrap_or("scratch"));
    let scratch = text(scratch.to_str().unwrap());
    // SAFETY: This function owns the server and frees it last. The command and
    // the scratch directory outlive it, and the cancelled scope is still
    // active when the tool runs.
    unsafe {
        let server = cbm_mcp_server_new(ptr::null());
        assert!(!server.is_null());
        cbm_mcp_server_set_search_scratch_dir_for_test(server, scratch.as_ptr());
        if let Some(command) = &command {
            cbm_mcp_server_set_search_scan_command_for_test(
                server,
                command.as_ptr(),
            );
        }
        if let Some(limit) = call.output_limit {
            cbm_mcp_server_set_search_output_limit_for_test(server, limit);
        }
        if let Some(timeout) = call.timeout_ms {
            cbm_mcp_server_set_search_scan_timeout_for_test(
                server, timeout, true,
            );
        }
        if call.cancelled {
            assert!(cbm_mcp_server_request_scope_begin(server));
            assert!(cbm_mcp_server_cancel_active(server.cast()));
        }
        let reply =
            cbm_mcp_handle_tool(server, c"search_code".as_ptr(), args.as_ptr());
        assert!(!reply.is_null(), "{}", call.args);
        let result = stable(CStr::from_ptr(reply).to_str().unwrap(), root);
        libc::free(reply.cast());
        cbm_mcp_server_free(server);
        result
    }
}

fn entries(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, Iterator::count)
}

fn replay(dir: &Path) -> Vec<Call> {
    write_sources(dir);
    let sql = GRAPHS.replace(ROOT, dir.to_str().unwrap());
    for section in sql.split("-- graph: ").skip(1) {
        let (name, sql) = section.split_once('\n').expect("a section body");
        create_graph(&dir.join(format!("graphs/{name}.db")), sql);
        if name == "app" {
            create_graph(&dir.join("one/app.db"), sql);
        }
    }
    create_graph(&dir.join("one/ghost.db"), "");
    fs::write(dir.join("one/broken.db"), "not a database ".repeat(600)).unwrap();

    CALLS
        .lines()
        .map(|line| {
            let mut next: Call = serde_json::from_str(line).unwrap();
            let cache = dir.join(match next.cache {
                Cache::Graphs => "graphs",
                Cache::One => "one",
                Cache::Empty => "empty",
            });
            // SAFETY: This child process runs one test, and no server thread
            // is alive between two calls.
            unsafe { env::set_var("CBM_CACHE_DIR", &cache) };
            let result = run(&next, dir);
            assert_eq!(entries(&dir.join("scratch")), 0, "{}", next.args);
            assert_eq!(entries(&cache.join("logs")), 0, "{}", next.args);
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

#[test]
fn responses_match_the_recorded_c_responses() {
    if let Some(dir) = env::var_os(CHILD) {
        let calls = thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || replay(Path::new(&dir)))
            .unwrap()
            .join()
            .unwrap();
        assert!(!calls.is_empty());
        if env::var_os(RECORD).is_some() {
            let lines: String = calls
                .iter()
                .map(|call| serde_json::to_string(call).unwrap() + "\n")
                .collect();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../src/mcp/testdata/search_code.jsonl");
            fs::write(path, lines).unwrap();
        }
        return;
    }
    let dir =
        env::temp_dir().join(format!("mori-search-code-{}", std::process::id()));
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
        // The scan of a project without nodes runs find and sort.
        .env("PATH", "/usr/bin:/bin")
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
