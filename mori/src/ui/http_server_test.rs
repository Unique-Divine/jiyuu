//! Replays requests to the UI server's own routes and compares every reply,
//! guard call and file change with a recording of the C server.
//! `MORI_UI_RECORD=1` rewrites the recording.
//!
//! The load tests stop the server and kill its clients at awkward times. They
//! passed on the C server before the port.
//!
//! The server reads its directories from the environment, so each test runs
//! its scenarios in a child process.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write as _};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::settings::test_dir::TestDir;

const CHILD: &str = "MORI_UI_SERVER_DIR";
const RECORDING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../src/ui/http_server.recorded"
);
const SECRET: [u8; 32] = [7; 32];

type IndexExecutor =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int;
type WatchIndex =
    unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void) -> c_int;
type MutationBegin = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;
type MutationEnd = unsafe extern "C" fn(*mut c_void, *const c_char);

unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_http_server_new(port: c_int) -> *mut c_void;
    fn cbm_http_server_new_read_only(port: c_int) -> *mut c_void;
    fn cbm_http_server_free(server: *mut c_void) -> bool;
    fn cbm_http_server_schedule_run(server: *mut c_void) -> bool;
    fn cbm_http_server_run(server: *mut c_void);
    fn cbm_http_server_stop(server: *mut c_void);
    fn cbm_http_server_port(server: *const c_void) -> c_int;
    fn cbm_http_server_set_watcher(server: *mut c_void, watcher: *mut c_void);
    fn cbm_http_server_set_index_executor(
        server: *mut c_void,
        executor: IndexExecutor,
        context: *mut c_void,
    );
    fn cbm_http_server_set_project_mutation_guard(
        server: *mut c_void,
        begin: MutationBegin,
        end: MutationEnd,
        context: *mut c_void,
    );
    fn cbm_http_server_set_readiness_secret(
        server: *mut c_void,
        secret: *const u8,
    );
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_open_memory() -> *mut c_void;
    fn cbm_store_upsert_project(
        store: *mut c_void,
        name: *const c_char,
        root: *const c_char,
    ) -> c_int;
    fn cbm_store_adr_store(
        store: *mut c_void,
        project: *const c_char,
        content: *const c_char,
    ) -> c_int;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_watcher_new(
        store: *mut c_void,
        index: WatchIndex,
        context: *mut c_void,
    ) -> *mut c_void;
    fn cbm_watcher_free(watcher: *mut c_void);
    fn cbm_watcher_watch(
        watcher: *mut c_void,
        project: *const c_char,
        root: *const c_char,
    ) -> bool;
    fn cbm_watcher_watch_count(watcher: *mut c_void) -> c_int;
}

fn c(text: impl Into<Vec<u8>>) -> CString {
    CString::new(text).unwrap()
}

/// The daemon's side of the server: the mutation guard and index executor.
#[derive(Default)]
struct Owner {
    /// Refuse every mutation.
    busy: AtomicBool,
    /// Hold `begin` until this is cleared.
    hold: AtomicBool,
    begins: AtomicUsize,
    /// Mutations allowed and not yet ended.
    held: AtomicI32,
    most_held: AtomicI32,
    ends: AtomicUsize,
    index_result: AtomicI32,
    index_blocked: AtomicBool,
    indexed: AtomicUsize,
    events: Mutex<Vec<String>>,
}

impl Owner {
    fn event(&self, name: &str, arguments: &[*const c_char]) {
        let mut line = name.to_owned();
        for &argument in arguments {
            // SAFETY: the server passes live C strings.
            let text = unsafe { CStr::from_ptr(argument) }.to_bytes();
            write!(line, " {}", text.escape_ascii()).unwrap();
        }
        self.events.lock().unwrap().push(line);
    }
}

unsafe extern "C" fn begin(owner: *mut c_void, project: *const c_char) -> bool {
    // SAFETY: every server in this file gets an Owner that outlives it.
    let owner = unsafe { &*owner.cast::<Owner>() };
    owner.begins.fetch_add(1, Ordering::SeqCst);
    while owner.hold.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(1));
    }
    let allowed = !owner.busy.load(Ordering::SeqCst);
    owner.event(if allowed { "begin" } else { "refuse" }, &[project]);
    if allowed {
        let held = owner.held.fetch_add(1, Ordering::SeqCst) + 1;
        owner.most_held.fetch_max(held, Ordering::SeqCst);
    }
    allowed
}

unsafe extern "C" fn end(owner: *mut c_void, project: *const c_char) {
    // SAFETY: as in begin.
    let owner = unsafe { &*owner.cast::<Owner>() };
    owner.event("end", &[project]);
    owner.held.fetch_sub(1, Ordering::SeqCst);
    owner.ends.fetch_add(1, Ordering::SeqCst);
}

unsafe extern "C" fn index(
    owner: *mut c_void,
    root: *const c_char,
    project: *const c_char,
) -> c_int {
    // SAFETY: as in begin.
    let owner = unsafe { &*owner.cast::<Owner>() };
    owner.event("index", &[root, project]);
    owner.indexed.fetch_add(1, Ordering::SeqCst);
    while owner.index_blocked.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(1));
    }
    owner.index_result.load(Ordering::SeqCst)
}

/// The watcher here only holds registrations.
unsafe extern "C" fn no_index(
    _: *const c_char,
    _: *const c_char,
    _: *mut c_void,
) -> c_int {
    0
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Daemon,
    /// The daemon server before its owner configured it.
    Bare,
    Standalone,
}

struct Server {
    handle: usize,
    thread: Option<JoinHandle<()>>,
    port: u16,
}

impl Server {
    fn start(mode: Mode, owner: &'static Owner, watcher: *mut c_void) -> Self {
        // SAFETY: the owner is static, and the caller keeps the watcher until
        // the server is gone. The thread is the server's only event loop.
        unsafe {
            cbm_alloc_init();
            let server = match mode {
                Mode::Standalone => cbm_http_server_new_read_only(0),
                _ => cbm_http_server_new(0),
            };
            assert!(!server.is_null());
            if mode == Mode::Daemon {
                let context = std::ptr::from_ref(owner).cast_mut().cast();
                cbm_http_server_set_watcher(server, watcher);
                cbm_http_server_set_index_executor(server, index, context);
                cbm_http_server_set_project_mutation_guard(
                    server, begin, end, context,
                );
                cbm_http_server_set_readiness_secret(server, SECRET.as_ptr());
            }
            assert!(cbm_http_server_schedule_run(server));
            let handle = server as usize;
            Self {
                handle,
                port: cbm_http_server_port(server) as u16,
                thread: Some(thread::spawn(move || {
                    cbm_http_server_run(handle as *mut c_void);
                })),
            }
        }
    }

    fn connect(&self) -> TcpStream {
        connect(self.port).unwrap()
    }

    fn send(&self, request: &[u8]) -> Vec<u8> {
        let mut socket = self.connect();
        socket.write_all(request).unwrap();
        let mut reply = Vec::new();
        socket.read_to_end(&mut reply).unwrap();
        reply
    }

    /// Stop the loop and join it, without freeing the server.
    fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: the server is live until free.
            unsafe { cbm_http_server_stop(self.handle as *mut c_void) };
            thread.join().unwrap();
        }
    }

    fn free(&mut self) -> bool {
        // SAFETY: a refused free leaves the server live.
        let freed = unsafe { cbm_http_server_free(self.handle as *mut c_void) };
        if freed {
            self.handle = 0;
        }
        freed
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.handle != 0 && !thread::panicking() {
            self.stop();
            let deadline = Instant::now() + Duration::from_secs(20);
            while !self.free() {
                assert!(Instant::now() < deadline, "server is still in use");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

fn connect(port: u16) -> std::io::Result<TcpStream> {
    let socket = TcpStream::connect(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    Ok(socket)
}

fn post(port: u16, path: &str, body: &[u8]) -> Vec<u8> {
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    request
}

fn get(port: u16, method: &str, target: &str) -> Vec<u8> {
    format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
        .into_bytes()
}

/// One cache directory with a server on it, and the transcript so far.
struct Replay<'a> {
    out: &'a mut String,
    root: PathBuf,
    cache: PathBuf,
    owner: &'static Owner,
    watcher: *mut c_void,
    watched: *mut c_void,
    server: Option<Server>,
    /// The text of the last note, which a repeat only refers to.
    last: String,
}

impl<'a> Replay<'a> {
    fn new(out: &'a mut String, root: &Path, name: &str, mode: Mode) -> Self {
        let cache = root.join(name);
        fs::create_dir(&cache).unwrap();
        fs::set_permissions(&cache, PermissionsExt::from_mode(0o755)).unwrap();
        writeln!(out, "# {name}").unwrap();
        let owner: &'static Owner = Box::leak(Box::default());
        // SAFETY: no server thread runs between scenarios. The store outlives
        // the watcher, and both outlive the server.
        let (watched, watcher) = unsafe {
            std::env::set_var("CBM_CACHE_DIR", &cache);
            cbm_alloc_init();
            let store = cbm_store_open_memory();
            let none = std::ptr::null_mut();
            (store, cbm_watcher_new(store, no_index, none))
        };
        assert!(!watcher.is_null());
        let server = Some(Server::start(mode, owner, watcher));
        Self {
            out,
            root: root.to_owned(),
            cache,
            owner,
            watcher,
            watched,
            server,
            last: String::new(),
        }
    }

    fn port(&self) -> u16 {
        self.server.as_ref().unwrap().port
    }

    fn note(&mut self, label: &str, bytes: &[u8]) {
        let port = format!(":{}", self.port());
        let mask = |bytes: &[u8]| {
            bytes
                .escape_ascii()
                .to_string()
                .replace(self.cache.to_str().unwrap(), "{CACHE}")
                .replace(self.root.to_str().unwrap(), "{ROOT}")
                .replace(&port, ":{PORT}")
        };
        let (label, text) =
            (clip(&mask(label.as_bytes())), shorten(mask(bytes)));
        if text == self.last {
            writeln!(self.out, "{label}\n    (the same)").unwrap();
        } else {
            writeln!(self.out, "{label}\n    {text}").unwrap();
            self.last = text;
        }
    }

    fn events(&mut self) {
        let events = std::mem::take(&mut *self.owner.events.lock().unwrap());
        if !events.is_empty() {
            self.note("calls", events.join("; ").as_bytes());
        }
    }

    fn request(&mut self, label: &str, request: &[u8]) {
        let reply = self.server.as_ref().unwrap().send(request);
        self.reply(label, &reply);
        self.events();
    }

    fn reply(&mut self, label: &str, reply: &[u8]) {
        let split = reply
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no head in the reply to {label}"));
        let body = &reply[split + 4..];
        let head = String::from_utf8(reply[..split].to_vec()).unwrap().replace(
            &format!("Content-Length: {}", body.len()),
            "Content-Length: {BODY}",
        );
        let shown = mask_size(body);
        self.note(label, &[head.as_bytes(), b"\r\n\r\n", &shown].concat());
    }

    fn get(&mut self, target: &str) {
        self.method("GET", target);
    }

    fn method(&mut self, method: &str, target: &str) {
        let request = get(self.port(), method, target);
        self.request(&format!("{method} {target}"), &request);
    }

    fn post(&mut self, path: &str, body: &[u8]) {
        let label = body.escape_ascii().to_string();
        let label = label.trim_end();
        self.request(
            &format!("POST {path} {label}"),
            &post(self.port(), path, body),
        );
    }

    /// Send a head whose lines may name `{PORT}`.
    fn head(&mut self, head: &str) {
        let request = head.replace("{PORT}", &self.port().to_string());
        self.request(&head.replace("\r\n", " | "), request.as_bytes());
    }

    /// Create `<cache>/<name>.db` with one project row.
    fn project(&self, name: &str, root: &[u8]) {
        let path = c(format!("{}/{name}.db", self.cache.display()));
        let (name, root) = (c(name), c(root));
        // SAFETY: every string outlives its call, and the store is closed once.
        unsafe {
            let store = cbm_store_open_path(path.as_ptr());
            assert!(!store.is_null());
            let stored =
                cbm_store_upsert_project(store, name.as_ptr(), root.as_ptr());
            assert_eq!(stored, 0);
            cbm_store_close(store);
        }
        self.sql(
            name.to_str().unwrap(),
            "UPDATE projects SET indexed_at='2001-01-01T00:00:00Z'",
        );
    }

    fn sql(&self, project: &str, sql: &str) {
        Connection::open(self.cache.join(format!("{project}.db")))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn adr(&self, project: &str, content: &[u8]) {
        let path = c(format!("{}/{project}.db", self.cache.display()));
        let (project, content) = (c(project), c(content));
        // SAFETY: as in project().
        unsafe {
            let store = cbm_store_open_path(path.as_ptr());
            assert!(!store.is_null());
            let stored =
                cbm_store_adr_store(store, project.as_ptr(), content.as_ptr());
            assert_eq!(stored, 0);
            cbm_store_close(store);
        }
        self.sql(
            &format!("{}.db.adr", project.to_str().unwrap()),
            "UPDATE project_summaries SET updated_at='2001-02-03T04:05:06Z'",
        );
    }

    fn watch(&self, project: &str) {
        let (project, root) = (c(project), c(self.root.to_str().unwrap()));
        // SAFETY: the watcher copies both names.
        assert!(unsafe {
            cbm_watcher_watch(self.watcher, project.as_ptr(), root.as_ptr())
        });
    }

    /// The files of the cache directory and the number of watches.
    fn state(&mut self) {
        let mut names: Vec<String> = fs::read_dir(&self.cache)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with("activity.db"))
            .collect();
        names.sort();
        // SAFETY: the watcher is live.
        let watches = unsafe { cbm_watcher_watch_count(self.watcher) };
        let state = format!("{} watches, files {}", watches, names.join(" "));
        self.note("state", state.as_bytes());
    }
}

impl Drop for Replay<'_> {
    fn drop(&mut self) {
        self.server = None;
        // SAFETY: the server that borrowed them is gone.
        unsafe {
            cbm_watcher_free(self.watcher);
            cbm_store_close(self.watched);
        }
    }
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(160) {
        Some((end, _)) => format!("{}... {} bytes", &text[..end], text.len()),
        None => text.to_owned(),
    }
}

/// Keep the start and a digest of a long reply, so the recording stays small.
fn shorten(text: String) -> String {
    if text.len() <= 1500 {
        return text;
    }
    let digest = Sha256::digest(&text);
    format!(
        "{}... {} bytes, sha256 {digest:x}",
        &text[..600],
        text.len()
    )
}

/// The caller's own numbers change between runs, and any Mori process on the
/// machine is listed, so only the field names are recorded.
fn processes(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "processes", Mode::Daemon);
    let request = get(replay.port(), "GET", "/api/processes");
    let reply = replay.server.as_ref().unwrap().send(&request);
    let text = String::from_utf8(reply).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let (fields, list) = body.split_once(r#""processes":["#).unwrap();
    assert!(list.ends_with("]}"));
    assert!(fields.contains(&format!(r#""self_pid":{},"#, std::process::id())));
    let head = head
        .split("\r\n")
        .filter(|line| !line.starts_with("Content-Length: "));
    let head = head.collect::<Vec<_>>().join(" | ");
    let mut fields = fields.replace(|c: char| c.is_ascii_digit(), "0");
    while fields.contains("00") {
        fields = fields.replace("00", "0");
    }
    replay.note(
        "GET /api/processes",
        format!("{head} | {fields}").as_bytes(),
    );
}

/// Every route in the table, and paths that nearly match one.
const PATHS: &[&str] = &[
    "/",
    "/index.html",
    "/assets/graph.js",
    "/api",
    "/api/",
    "/api%2Ftree",
    "/api/layout/legacy",
    "/api/xrepo/links/legacy",
    "/api/xrepo/summary/",
    "/api/tree/legacy",
    "/api/symbol-history/old",
    "/api/who/x",
    "/api/symbols",
    "/api/metrics-old",
    "/api/why/",
    "/api/handouts",
    "/api/blaster",
    "/api/bridges/",
    "/api/scents",
    "/api/traces",
    "/api/repository-map/",
    "/api/impact-analysis/",
    "/api/impact/x",
    "/api/flows/legacy",
    "/api/flow/",
    "/api/repo-info-extra",
    "/api/index",
    "/api/index-status/",
    "/api/index-statuses",
    "/api/project",
    "/api/project-health",
    "/api/projects",
    "/api/browse-extra?path=/no/such/directory",
    "/api/adr",
    "/api/adrs",
    "/api/processes/",
    "/api/process-kill",
    "/api/ui-config/",
    "/api/config/",
    "/rpc",
    "/rpc2",
    "/rpc/",
    "/__cbm/ui-readiness",
    "/__cbm/ui-readiness/",
];

fn routes(out: &mut String, root: &Path) {
    for (name, mode) in [
        ("routes-daemon", Mode::Daemon),
        ("routes-standalone", Mode::Standalone),
    ] {
        let mut replay = Replay::new(out, root, name, mode);
        for method in ["GET", "HEAD", "POST", "DELETE", "PUT", "OPTIONS"] {
            for path in PATHS {
                if method == "POST" {
                    replay.post(path, b"");
                } else {
                    replay.method(method, path);
                }
            }
        }
    }
}

fn security(out: &mut String, root: &Path) {
    for (name, mode) in [
        ("security-daemon", Mode::Daemon),
        ("security-standalone", Mode::Standalone),
    ] {
        let mut replay = Replay::new(out, root, name, mode);
        for head in [
            "GET /x HTTP/1.1\r\n\r\n",
            "GET /x HTTP/1.0\r\n\r\n",
            "GET /x HTTP/1.1\r\nHost:\r\n\r\n",
            "GET /x HTTP/1.0\r\nOrigin: http://127.0.0.1:{PORT}\r\n\r\n",
            "OPTIONS /x HTTP/1.1\r\nHost: evil.example.com\r\n\r\n",
            "GET /x HTTP/1.1\r\nHost: evil.example.com:{PORT}\r\n\r\n",
        ] {
            replay.head(head);
        }
        for host in [
            "127.0.0.1:{PORT}",
            "localhost:{PORT}",
            "LOCALHOST:{PORT}",
            "127.0.0.1",
            "127.0.0.1:1",
            "127.0.0.1:{PORT}0",
            "[::1]:{PORT}",
            "localhost.evil.example.com:{PORT}",
        ] {
            replay.head(&format!("GET /x HTTP/1.1\r\nHost: {host}\r\n\r\n"));
            for origin in [
                "http://127.0.0.1:{PORT}",
                "http://localhost:{PORT}",
                "https://127.0.0.1:{PORT}",
                "http://127.0.0.1:1",
                "http://127.0.0.1:{PORT}/",
                "http://evil.example.com",
                "null",
            ] {
                replay.head(&format!(
                    "OPTIONS /rpc HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n\r\n"
                ));
            }
        }
        for path in ["/rpc", "/api", "/api/nope", "/apis", "/x", "/api/adr"] {
            for content_type in [
                "",
                "Content-Type: text/plain\r\n",
                "Content-Type: application/json\r\n",
                "Content-Type: APPLICATION/Json ; charset=utf-8\r\n",
                "Content-Type: application/json\t;x\r\n",
                "Content-Type: application/jsonp\r\n",
                "Content-Type: application/json x\r\n",
                "Content-Type: application/jso\r\n",
            ] {
                replay.head(&format!(
                    "POST {path} HTTP/1.1\r\nHost: localhost:{{PORT}}\r\n{content_type}\r\n"
                ));
            }
        }
        replay.head(
            "DELETE /api/project HTTP/1.1\r\nHost: localhost:{PORT}\r\n\r\n",
        );
        replay.head(
            "DELETE /api/project HTTP/1.1\r\nHost: localhost:{PORT}\r\n\
             Origin: http://localhost:{PORT}\r\n\r\n",
        );
    }
}

fn readiness(out: &mut String, root: &Path) {
    let hex = "202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f";
    for (name, mode) in
        [("readiness", Mode::Daemon), ("readiness-unset", Mode::Bare)]
    {
        let mut replay = Replay::new(out, root, name, mode);
        for query in [
            format!("?challenge={hex}"),
            format!("?challenge={}", hex.to_uppercase()),
            format!("?challenge={}", hex.replace('f', "g")),
            format!("?challenge={}", &hex[1..]),
            format!("?challenge={hex}0"),
            format!("?challenge={hex}&extra=1"),
            format!("?x=1&challenge={hex}"),
            format!("?challengE={hex}"),
            "?".into(),
            String::new(),
        ] {
            replay.get(&format!("/__cbm/ui-readiness{query}"));
        }
    }
}

fn rpc(out: &mut String, root: &Path) {
    let call = |params: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#
        )
    };
    let tool = |name: &str, arguments: &str| {
        call(&format!(r#"{{"name":"{name}","arguments":{arguments}}}"#))
    };
    let deep = |depth: usize| {
        let nested = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        tool(
            "get_graph_schema",
            &format!(r#"{{"project":"none","x":{nested}}}"#),
        )
    };
    let mut bodies: Vec<Vec<u8>> = [
        "{",
        "[]",
        "null",
        "{} x",
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":7,"params":{"name":"index_status"}}"#,
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_graph_schema","arguments":{"project":"none"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","method":"tools/call","params":{"name":"index_status"}}"#,
        r#"{"jsonrpc":"2.0","id":"s","method":"tools\u002fcall","params":{"name":"get_graph_schema","arguments":{"project":"none"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method\u0000x":"tools/call","params":{"name":"get_graph_schema"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call\u0000x","params":{"name":"get_graph_schema","arguments":{"project":"none"}}}"#,
    ]
    .map(|body| body.as_bytes().to_vec())
    .into();
    for params in [
        r#"{"name":"get_graph_schema","name":"get_graph_schema"}"#,
        r#"{"name":"manage_adr"}"#,
        r#"{"name":"manage_adr","arguments":7}"#,
        r#"{"name":"manage_adr","arguments":{"mode":"get"},"arguments":{"mode":"get"}}"#,
        r#"["name","get_graph_schema"]"#,
        r#"{"name":null}"#,
        "{}",
    ] {
        bodies.push(call(params).into());
    }
    for (name, arguments) in [
        ("get_graph_schema", r#"{"project":"none"}"#),
        ("get_graph_schemas", "{}"),
        ("index_repository", r#"{"repo_path":"/tmp"}"#),
        ("delete_project", r#"{"project":"none"}"#),
        ("ingest_traces", "{}"),
        ("manage_adr", r#"{"project":"none"}"#),
        ("manage_adr", r#"{"project":"none","mode":"get"}"#),
        ("manage_adr", r#"{"project":"none","mode":"sections"}"#),
        ("manage_adr", r#"{"project":"none","mode":"update"}"#),
        ("manage_adr", r#"{"project":"none","mode":7}"#),
        (
            "manage_adr",
            r#"{"project":"none","mode":"get","mode":"get"}"#,
        ),
        ("manage_adr", r#"{"project":"none","mode\u0000":"update"}"#),
        (
            "manage_adr",
            r#"{"project":"none","mode":"get\u0000update"}"#,
        ),
        ("detect_changes", r#"{"project":"none"}"#),
        (
            "query_graph",
            r#"{"project":"none","query":"MATCH (n) RETURN n"}"#,
        ),
    ] {
        bodies.push(tool(name, arguments).into());
    }
    bodies.push(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"\xff\"}".into());
    bodies.push(b"{\"jsonrpc\":\"2.0\"}\0".into());
    bodies.push(deep(500).into());
    bodies.push(deep(4000).into());
    bodies.push(deep(5000).into());
    bodies.push(deep(400_000).into());
    bodies.push("[".repeat(1024 * 1024).into());
    let mut large = tool("get_graph_schema", r#"{"project":"none"}"#);
    large.push_str(&" ".repeat(1024 * 1024 - large.len()));
    bodies.push(large.into());
    for (name, mode) in [
        ("rpc-daemon", Mode::Daemon),
        ("rpc-standalone", Mode::Standalone),
    ] {
        let mut replay = Replay::new(out, root, name, mode);
        replay.post("/rpc", b"");
        for body in &bodies {
            replay.post("/rpc", body);
        }
    }
}

fn git(directory: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "user.name=a", "-c", "user.email=a@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// `/api/repo-info`, `/api/project-health` and `/api/adr`, which read a store.
fn stores(out: &mut String, root: &Path) {
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "feature/x"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(
        &repo,
        &["remote", "add", "origin", "git@example.invalid:o/r.git"],
    );

    for (name, mode) in [
        ("stores-daemon", Mode::Daemon),
        ("stores-standalone", Mode::Standalone),
        ("stores-bare", Mode::Bare),
    ] {
        let mut replay = Replay::new(out, root, name, mode);
        replay.project("good", repo.as_os_str().as_encoded_bytes());
        replay.adr("good", b"# Title\nquote \" slash \\ tab \t \xc3\xa9");
        replay.project("control", b"/x");
        replay.adr("control", b"cr\r\nbell\x07 unit\x1f");
        replay.project("plain", b"/no/such/root");
        replay.sql("plain", "UPDATE projects SET indexed_at='a\"b\\c\nd'");
        replay.project("odd", b"/q\"uote\\back\tslash\x01");
        replay.project("long", "/long".repeat(400).as_bytes());
        replay.project("quotes", "\"".repeat(1100).as_bytes());
        replay.project("empty-root", b"");
        replay.sql("empty-root", "UPDATE projects SET indexed_at=''");
        replay.project("other", b"/x");
        replay.sql("other", "UPDATE projects SET name='renamed'");
        replay.project("bytes", b"/x\xff");
        replay.sql(
            "bytes",
            "UPDATE projects SET indexed_at=CAST(x'61ff' AS TEXT)",
        );
        fs::write(replay.cache.join("corrupt.db"), "not a database").unwrap();
        fs::write(replay.cache.join("zero.db"), "").unwrap();
        fs::create_dir(replay.cache.join("folder.db")).unwrap();
        replay.watch("good");
        for (route, key) in [
            ("/api/repo-info", "project"),
            ("/api/project-health", "name"),
            ("/api/adr", "project"),
        ] {
            replay.get(route);
            for value in [
                "",
                "good",
                "good&x=1",
                "g%6fod",
                "good%zz",
                "good%2",
                "control",
                "missing",
                "..%2Fgood",
                ".good",
                "a b",
                "plain",
                "odd",
                "long",
                "quotes",
                "empty-root",
                "other",
                "bytes",
                "corrupt",
                "zero",
                "folder",
            ] {
                replay.get(&format!("{route}?{key}={value}"));
            }
            for length in [255, 256] {
                replay.get(&format!("{route}?{key}={}", "a".repeat(length)));
            }
            replay.get(&format!("{route}?x{key}=good&{key}=good&{key}=plain"));
        }
        replay.state();
    }
}

/// Hide the size of a store file, which is not part of the contract.
fn mask_size(body: &[u8]) -> Vec<u8> {
    let key = br#""size_bytes":"#;
    let found = body.windows(key.len()).position(|window| window == key);
    let Some(start) = found.map(|start| start + key.len()) else {
        return body.to_vec();
    };
    let digits = body[start..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit());
    let end = start + digits.count();
    [&body[..start], b"{SIZE}", &body[end..]].concat()
}

fn adr_save(out: &mut String, root: &Path) {
    for (name, mode) in [("adr-save", Mode::Daemon), ("adr-bare", Mode::Bare)] {
        let mut replay = Replay::new(out, root, name, mode);
        replay.project("good", b"/x");
        fs::write(replay.cache.join("corrupt.db"), "not a database").unwrap();
        fs::create_dir(replay.cache.join("folder.db")).unwrap();
        let sized = |length: usize| {
            let head = r#"{"project":"good","content":""#;
            let fill = "c".repeat(length - head.len() - 2);
            format!("{head}{fill}\"}}")
        };
        let mut bodies: Vec<Vec<u8>> = [
            "",
            "{",
            "[]",
            "{}",
            r#"{"project":"good"}"#,
            r#"{"content":"text"}"#,
            r#"{"project":7,"content":"text"}"#,
            r#"{"project":"good","content":null}"#,
            r#"{"project":"good","content":"first"}"#,
            r#"{"project":"good","content":"a \"quote\"\nline\ttab \u00e9 \\"}"#,
            r#"{"project":"good","content":"cut\u0000here"}"#,
            r#"{"project":"good\u0000x","content":"cut name"}"#,
            r#"{"project":"good","project":"other","content":"first wins"}"#,
            r#"{"project":"good","content":""}"#,
            r#"{"project":"","content":"text"}"#,
            r#"{"project":"../good","content":"text"}"#,
            r#"{"project":"new","content":"creates a store"}"#,
            r#"{"project":"corrupt","content":"text"}"#,
            r#"{"project":"folder","content":"text"}"#,
        ]
        .map(|body| body.as_bytes().to_vec())
        .into();
        bodies.push(b"{\"project\":\"good\",\"content\":\"\xff\"}".into());
        bodies.push(sized(16384).into());
        bodies.push(sized(16385).into());
        for body in &bodies {
            replay.post("/api/adr", body);
            let content = Connection::open(replay.cache.join("good.db.adr.db"))
                .unwrap()
                .query_row("SELECT summary FROM project_summaries", [], |row| {
                    row.get::<_, Vec<u8>>(0)
                        .or_else(|_| row.get::<_, String>(0).map(Into::into))
                })
                .unwrap_or_else(|error| error.to_string().into());
            replay.note("stored", &content);
        }
        replay.owner.busy.store(true, Ordering::SeqCst);
        replay.post("/api/adr", br#"{"project":"good","content":"while busy"}"#);
        replay.state();
    }
}

fn delete(out: &mut String, root: &Path) {
    for (name, mode) in [("delete", Mode::Daemon), ("delete-bare", Mode::Bare)] {
        let mut replay = Replay::new(out, root, name, mode);
        for project in ["one", "two", "busy", "kept"] {
            for suffix in ["", "-wal", "-shm"] {
                let file = format!("{project}.db{suffix}");
                fs::write(replay.cache.join(file), "x").unwrap();
            }
            replay.watch(project);
        }
        replay.watch("gone");
        fs::create_dir(replay.cache.join("folder.db")).unwrap();
        replay.watch("folder");
        for query in [
            "",
            "?name=",
            "?name=%zz",
            "?project=one",
            "?name=..%2Fone",
            "?name=one.db%2F",
            "?name=gone",
            "?name=one",
            "?name=one",
            "?name=folder",
        ] {
            replay.method("DELETE", &format!("/api/project{query}"));
            replay.state();
        }
        replay.method("DELETE", "/api/project-health?name=two");
        replay.state();
        replay.owner.busy.store(true, Ordering::SeqCst);
        replay.method("DELETE", "/api/project?name=busy");
        replay.state();
    }
}

fn browse(out: &mut String, root: &Path) {
    let base = root.join("browse");
    for name in [
        "one/child",
        "quote/a\"b\\c",
        "hidden/.git",
        "tab/a\tb\x01",
        "q\"uote\\dir/x",
        "é/ü",
        "empty",
        "locked",
    ] {
        fs::create_dir_all(base.join(name)).unwrap();
    }
    fs::write(base.join("one/file"), "").unwrap();
    std::os::unix::fs::symlink(base.join("one"), base.join("empty/link"))
        .unwrap();
    let long = "n".repeat(250);
    for index in 0..201 {
        fs::create_dir_all(base.join(format!("many/d{index}"))).unwrap();
        fs::create_dir_all(base.join(format!("wide/{long}{index:03}"))).unwrap();
    }
    fs::create_dir_all(base.join("escapes").join("\x01".repeat(200))).unwrap();
    let locked = base.join("locked");
    fs::set_permissions(&locked, PermissionsExt::from_mode(0o000)).unwrap();
    let mut replay = Replay::new(out, root, "browse-cache", Mode::Daemon);
    let base = base.to_str().unwrap().to_owned();
    // SAFETY: the server thread is idle.
    unsafe { std::env::set_var("HOME", format!("{base}/one")) };
    std::env::set_current_dir(format!("{base}/one")).unwrap();
    for query in [
        String::new(),
        "?path=".into(),
        "?path=%zz".into(),
        format!("?path={base}/one%zz"),
        format!("?path={base}/one"),
        format!("?path={base}/one/"),
        format!("?path={base}/one/child"),
        format!("?path={base}/one/file"),
        format!("?path={base}%5Cone"),
        format!("?path={base}/quote"),
        format!("?path={base}/hidden"),
        format!("?path={base}/tab"),
        format!("?path={base}/q%22uote%5Cdir"),
        format!("?path={base}/%C3%A9"),
        format!("?path={base}/empty"),
        format!("?path={base}/escapes"),
        format!("?path={base}/locked"),
        format!("?path={base}/none"),
        "?path=one".into(),
        "?path=.".into(),
    ] {
        replay.get(&format!("/api/browse{query}"));
    }

    // These replies depend on the directory order or on the length of the
    // test's own path, so only their shape is recorded.
    let body = |path: &str| {
        let server = replay.server.as_ref().unwrap();
        let target = format!("/api/browse?path={path}");
        let reply = server.send(&get(server.port, "GET", &target));
        let text = String::from_utf8(reply).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        body.to_owned()
    };
    let many = body(&format!("{base}/many"));
    let names = many.split('"').filter(|part| {
        part.strip_prefix('d')
            .is_some_and(|rest| rest.parse::<u8>().is_ok())
    });
    let names = names.count();
    let wide = body(&format!("{base}/wide"));
    let cut = format!(r#"{{"path":"{base}/wide","dirs":["{long}"#);
    assert!(wide.starts_with(&cut));
    let padded = |length: usize| {
        let path = format!("{base}/one");
        format!("{path}{}", "/".repeat(length - path.len()))
    };
    let echoed = [1023, 1024].map(|length| {
        let path = padded(length);
        body(&path).starts_with(&format!(r#"{{"path":"{path}""#))
    });
    let shape = format!(
        "many lists {names}, wide has {} bytes, \
         paths of 1023 and 1024 bytes are used: {echoed:?}",
        wide.len()
    );
    replay.note("browse limits", shape.as_bytes());
    fs::set_permissions(&locked, PermissionsExt::from_mode(0o755)).unwrap();
}

fn index_jobs(out: &mut String, root: &Path) {
    {
        let mut replay = Replay::new(out, root, "index-bare", Mode::Bare);
        replay.post("/api/index", b"");
        replay.post("/api/index", br#"{"root_path":"/"}"#);
        replay.get("/api/index-status");
    }
    let mut replay = Replay::new(out, root, "index-jobs", Mode::Daemon);
    let base = root.join("index");
    for name in ["plain", "q\"uote\\d", "deep"] {
        fs::create_dir_all(base.join(name)).unwrap();
    }
    fs::write(base.join("file"), "").unwrap();
    std::os::unix::fs::symlink(base.join("plain"), base.join("link")).unwrap();
    let base = base.to_str().unwrap().to_owned();
    let body = |path: &str| format!(r#"{{"root_path":"{path}"}}"#);
    let padded = |length: usize| {
        let text = body(&format!("{base}/none"));
        format!("{text}{}", " ".repeat(length - text.len()))
    };
    for text in [
        String::new(),
        "{".into(),
        "[]".into(),
        "{}".into(),
        r#"{"root_path":7}"#.into(),
        body(""),
        body("/"),
        body("/etc"),
        body(&format!("{base}/none")),
        body(&format!("{base}/file")),
        padded(4096),
        padded(4097),
    ] {
        replay.post("/api/index", text.as_bytes());
    }
    replay.get("/api/index-status");

    // Each accepted job is finished before the next request, so it goes to
    // the first slot again.
    let idle = |replay: &Replay<'_>, jobs: usize| {
        let owner = replay.owner;
        wait("index job", || owner.indexed.load(Ordering::SeqCst) == jobs);
        let server = replay.server.as_ref().unwrap();
        let status = get(server.port, "GET", "/api/index-status");
        wait("index status", || {
            let reply = server.send(&status);
            !String::from_utf8_lossy(&reply).contains("indexing")
        });
        // The slot is free a moment after its status says so.
        thread::sleep(Duration::from_millis(50));
        replay
            .owner
            .events
            .lock()
            .unwrap()
            .drain(..)
            .collect::<Vec<_>>()
    };
    let submit = |replay: &mut Replay<'_>, text: &str| {
        // The worker reports its start at any time, so hold it for the note.
        let owner = replay.owner;
        let jobs = owner.indexed.load(Ordering::SeqCst) + 1;
        let request = post(replay.port(), "/api/index", text.as_bytes());
        let reply = replay.server.as_ref().unwrap().send(&request);
        replay.reply(&format!("POST /api/index {text}"), &reply);
        let events = idle(replay, jobs);
        replay.note("calls", events.join("; ").as_bytes());
        replay.get("/api/index-status");
    };
    let named = |path: &str, name: &str| {
        format!(r#"{{"root_path":"{base}/{path}","project_name":{name}}}"#)
    };
    submit(&mut replay, &named("plain", r#""named""#));
    submit(&mut replay, &named("plain/../link/.", "7"));
    submit(&mut replay, &named(r#"q\"uote\\d"#, r#""a \"b\"""#));
    let long = format!("\"{}\"", "p".repeat(300));
    submit(&mut replay, &named("plain", &long));
    replay.owner.index_result.store(1, Ordering::SeqCst);
    submit(&mut replay, &named("deep", r#""failing""#));
    replay.owner.index_result.store(0, Ordering::SeqCst);

    replay.owner.index_blocked.store(true, Ordering::SeqCst);
    let before = replay.owner.indexed.load(Ordering::SeqCst);
    for number in 1..=5 {
        let text = named("plain", &format!("\"blocked{number}\""));
        let request = post(replay.port(), "/api/index", text.as_bytes());
        let reply = replay.server.as_ref().unwrap().send(&request);
        replay.reply(&format!("POST /api/index {text}"), &reply);
        let started = before + number.min(4);
        let owner = replay.owner;
        wait("blocked job", || {
            owner.indexed.load(Ordering::SeqCst) == started
        });
    }
    replay.events();
    replay.get("/api/index-status");
    replay.owner.index_blocked.store(false, Ordering::SeqCst);
    idle(&replay, before + 4);
    replay.get("/api/index-status");

    // The policy reads the boundary from the environment.
    // SAFETY: the server thread is idle.
    unsafe { std::env::set_var("CBM_ALLOWED_ROOT", format!("{base}/plain")) };
    replay.post("/api/index", named("deep", "\"x\"").as_bytes());
    replay.post("/api/index", named("plain/../deep", "\"x\"").as_bytes());
    // SAFETY: as above.
    unsafe { std::env::remove_var("CBM_ALLOWED_ROOT") };
}

fn transcript(root: &Path) -> String {
    let mut out = String::new();
    routes(&mut out, root);
    security(&mut out, root);
    readiness(&mut out, root);
    rpc(&mut out, root);
    processes(&mut out, root);
    stores(&mut out, root);
    adr_save(&mut out, root);
    delete(&mut out, root);
    browse(&mut out, root);
    index_jobs(&mut out, root);
    out
}

/// Run the test `name` of this module again in a clean environment.
fn child(name: &str) -> TestDir {
    let dir = TestDir::new("ui-server");
    let module = module_path!().split_once("::").unwrap().1;
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg(format!("{module}::{name}"))
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", dir.path())
        .env("CBM_RUNTIME_DIR", dir.path())
        .env("CBM_WORKERS", "1")
        .env(CHILD, dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    dir
}

fn child_root() -> Option<PathBuf> {
    std::env::var_os(CHILD).map(PathBuf::from)
}

#[test]
fn replies_match_the_recorded_c_server() {
    if let Some(root) = child_root() {
        fs::write(root.join("transcript"), transcript(&root)).unwrap();
        return;
    }
    let dir = child("replies_match_the_recorded_c_server");
    let actual = fs::read_to_string(dir.path().join("transcript"))
        .expect("the child wrote its transcript");
    if std::env::var_os("MORI_UI_RECORD").is_some() {
        fs::write(RECORDING, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(RECORDING).unwrap();
    let mut label = "";
    for (number, (actual, expected)) in
        actual.lines().zip(expected.lines()).enumerate()
    {
        if !expected.starts_with("    ") {
            label = expected;
        }
        assert_eq!(actual, expected, "line {}, {label}", number + 1);
    }
    assert_eq!(actual.lines().count(), expected.lines().count());
}

/// Close with a reset, so the server sees a killed client and not a clean end.
fn kill(socket: TcpStream) {
    socket2::SockRef::from(&socket)
        .set_linger(Some(Duration::ZERO))
        .unwrap();
}

/// Send mutations until `done`, killing most clients partway: inside the
/// head, inside the body, right after the request, and inside the reply.
fn mutate(port: u16, seed: usize, done: &AtomicBool) -> usize {
    let mut finished = 0;
    for round in seed.. {
        if done.load(Ordering::SeqCst) {
            break;
        }
        let request = match round % 3 {
            0 => get(port, "DELETE", "/api/project?name=victim"),
            1 => post(
                port,
                "/api/adr",
                br#"{"project":"victim","content":"text"}"#,
            ),
            _ => post(
                port,
                "/api/adr",
                br#"{"project":"folder","content":"text"}"#,
            ),
        };
        // The listener goes away while the last clients still connect.
        let Ok(mut socket) = connect(port) else {
            continue;
        };
        let cut = match round % 5 {
            0 => request.len() / 3,
            1 => request.len() - 1,
            _ => request.len(),
        };
        if socket.write_all(&request[..cut]).is_err() {
            continue;
        }
        let mut reply = Vec::new();
        match round % 5 {
            0..=2 => kill(socket),
            3 => {
                let _ = socket.read(&mut [0; 9]);
                kill(socket);
            }
            _ => {
                if socket.read_to_end(&mut reply).is_ok()
                    && reply.starts_with(b"HTTP/1.1 ")
                {
                    finished += 1;
                }
            }
        }
    }
    finished
}

/// Ends the clients when it is dropped, so that a failed check fails the test
/// and does not leave its scope waiting for them.
struct Finish<'a>(&'a AtomicBool);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn load_cache(root: &Path) {
    let cache = root.join("load");
    fs::create_dir(&cache).unwrap();
    fs::create_dir(cache.join("folder.db")).unwrap();
    // SAFETY: no server runs yet.
    unsafe { std::env::set_var("CBM_CACHE_DIR", &cache) };
}

fn assert_released(owner: &Owner) {
    let allowed = owner.begins.load(Ordering::SeqCst);
    assert_eq!(owner.held.load(Ordering::SeqCst), 0, "a mutation is held");
    assert_eq!(owner.ends.load(Ordering::SeqCst), allowed);
    assert!(owner.most_held.load(Ordering::SeqCst) <= 1);
}

#[test]
fn killed_clients_never_keep_a_mutation() {
    let Some(root) = child_root() else {
        child("killed_clients_never_keep_a_mutation");
        return;
    };
    load_cache(&root);
    let owner: &'static Owner = Box::leak(Box::default());
    let mut server = Server::start(Mode::Daemon, owner, std::ptr::null_mut());
    let done = AtomicBool::new(false);
    let port = server.port;
    let finished: usize = thread::scope(|scope| {
        let finish = Finish(&done);
        let clients: Vec<_> = (0..6)
            .map(|seed| {
                let done = &done;
                scope.spawn(move || mutate(port, seed, done))
            })
            .collect();
        // A count, not a time: a busy disk makes every mutation slow.
        wait("mutations", || owner.begins.load(Ordering::SeqCst) > 100);
        drop(finish);
        clients
            .into_iter()
            .map(|client| client.join().unwrap())
            .sum()
    });
    assert!(finished > 5, "{finished} complete replies");
    // The loop still serves, and it is past every killed client.
    let reply = server.send(&get(port, "GET", "/api/index-status"));
    assert!(reply.starts_with(b"HTTP/1.1 200 OK"));
    assert_released(owner);
    server.stop();
    assert!(server.free());
}

#[test]
fn stop_under_load_returns_and_releases_everything() {
    let Some(root) = child_root() else {
        child("stop_under_load_returns_and_releases_everything");
        return;
    };
    load_cache(&root);
    for round in 0..40 {
        let owner: &'static Owner = Box::leak(Box::default());
        let mut server =
            Server::start(Mode::Daemon, owner, std::ptr::null_mut());
        let done = AtomicBool::new(false);
        let port = server.port;
        thread::scope(|scope| {
            let _finish = Finish(&done);
            for seed in 0..4 {
                let done = &done;
                scope.spawn(move || mutate(port, seed, done));
            }
            wait("load", || owner.begins.load(Ordering::SeqCst) > 0);
            thread::sleep(Duration::from_millis(round % 8));
            let started = Instant::now();
            server.stop();
            assert!(started.elapsed() < Duration::from_secs(5));
            assert_released(owner);
            assert!(server.free(), "a stopped server is free to go");
        });
        // The same port can be bound again, once no client of another test
        // borrows it.
        // SAFETY: the new server never runs, and free accepts NULL.
        wait("the port", || unsafe {
            let again = cbm_http_server_new(port.into());
            assert!(cbm_http_server_free(again));
            !again.is_null()
        });
    }
}

#[test]
fn stop_waits_for_the_mutation_in_progress() {
    let Some(root) = child_root() else {
        child("stop_waits_for_the_mutation_in_progress");
        return;
    };
    load_cache(&root);
    for request in [
        |port| get(port, "DELETE", "/api/project?name=victim"),
        |port| {
            post(
                port,
                "/api/adr",
                br#"{"project":"victim","content":"text"}"#,
            )
        },
    ] {
        let owner: &'static Owner = Box::leak(Box::default());
        owner.hold.store(true, Ordering::SeqCst);
        let mut server =
            Server::start(Mode::Daemon, owner, std::ptr::null_mut());
        let mut client = server.connect();
        client.write_all(&request(server.port)).unwrap();
        wait("begin", || owner.begins.load(Ordering::SeqCst) == 1);
        let handle = server.handle;
        // SAFETY: stop may run beside the loop. A refused free changes
        // nothing.
        unsafe {
            cbm_http_server_stop(handle as *mut c_void);
            assert!(!cbm_http_server_free(handle as *mut c_void));
        }
        // The client is cut off while the handler still runs.
        assert_eq!(client.read(&mut [0; 1]).unwrap_or(0), 0);
        assert!(!server.thread.as_ref().unwrap().is_finished());
        owner.hold.store(false, Ordering::SeqCst);
        server.stop();
        assert_eq!(owner.begins.load(Ordering::SeqCst), 1);
        assert_released(owner);
        assert!(server.free());
    }
}

#[test]
fn a_running_index_job_keeps_the_server() {
    let Some(root) = child_root() else {
        child("a_running_index_job_keeps_the_server");
        return;
    };
    load_cache(&root);
    let owner: &'static Owner = Box::leak(Box::default());
    owner.index_blocked.store(true, Ordering::SeqCst);
    let mut server = Server::start(Mode::Daemon, owner, std::ptr::null_mut());
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let body = format!(r#"{{"root_path":"{}"}}"#, project.display());
    let request = post(server.port, "/api/index", body.as_bytes());
    // The job outlives a client that never reads its 202.
    let mut socket = server.connect();
    socket.write_all(&request).unwrap();
    kill(socket);
    assert!(server.send(&request).starts_with(b"HTTP/1.1 202 Accepted"));
    wait("two jobs", || owner.indexed.load(Ordering::SeqCst) == 2);
    server.stop();
    let started = Instant::now();
    assert!(!server.free());
    assert!(started.elapsed() < Duration::from_secs(1));
    owner.index_blocked.store(false, Ordering::SeqCst);
    wait("free", || {
        // SAFETY: only a refused free is repeated.
        unsafe { cbm_http_server_free(server.handle as *mut c_void) }
    });
    server.handle = 0;
}
