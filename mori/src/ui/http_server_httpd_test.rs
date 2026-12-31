use super::*;
use crate::settings::test_dir::TestDir;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn isolated(test: impl FnOnce(&Path)) {
    with_env(|_, _| {}, test)
}
fn with_env(
    configure: impl FnOnce(&mut Command, &Path),
    test: impl FnOnce(&Path),
) {
    const CHILD: &str = "MORI_HTTPD_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        test(Path::new(&root));
        return;
    }
    let dir = TestDir::new("httpd");
    let root = dir.path();
    for name in ["cache", "root", "home"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.env_remove("CBM_ALLOWED_ROOT");
    command.env_remove("CBM_UI_LOG_ROTATE_BYTES");
    configure(&mut command, root);
    let current = thread::current();
    let name = current.name().unwrap();
    let output = command
        .args(["--exact", name, "--nocapture"])
        .current_dir(root)
        .env(CHILD, root)
        .env("HOME", root.join("home"))
        .env("CBM_CACHE_DIR", root.join("cache"))
        .env("CBM_RUNTIME_DIR", root)
        .env("TMPDIR", root)
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
}

struct Running {
    raw: *mut Server,
    port: i32,
    worker: Option<thread::JoinHandle<()>>,
}
impl Running {
    fn new() -> Self {
        Self::start(false, |_| {})
    }
    fn start(read_only: bool, configure: impl FnOnce(*mut Server)) -> Self {
        let raw = if read_only {
            cbm_http_server_new_read_only(0)
        } else {
            cbm_http_server_new(0)
        };
        assert!(!raw.is_null());
        configure(raw);
        let handle = raw as usize;
        // SAFETY: The worker owns the scheduled run. Drop joins it before freeing the server.
        unsafe {
            assert!(cbm_http_server_schedule_run(raw));
            let port = cbm_http_server_port(raw);
            let worker = Some(thread::spawn(move || {
                cbm_http_server_run(handle as *mut Server)
            }));
            Self { raw, port, worker }
        }
    }
    fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            // SAFETY: The server is live through join.
            unsafe { cbm_http_server_stop(self.raw) };
            worker.join().unwrap();
        }
    }
    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", self.port as u16)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        s
    }
    fn send(&self, request: &str) -> String {
        let mut socket = self.connect();
        socket.write_all(request.as_bytes()).unwrap();
        let mut reply = Vec::new();
        socket.read_to_end(&mut reply).unwrap();
        String::from_utf8(reply).unwrap()
    }
    fn request(&self, request: &str, expected: i32) -> String {
        let reply = self.send(request);
        assert_eq!(status(&reply), expected, "{reply}");
        reply
    }
    fn get(&self, path: &str, expected: i32) -> String {
        self.request(
            &format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                self.port
            ),
            expected,
        )
    }
    fn post(&self, path: &str, data: &str, expected: i32) -> String {
        self.request(&format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",self.port,data.len()),expected)
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
        let deadline = Instant::now() + Duration::from_secs(2);
        // SAFETY: A refused free keeps this handle valid for another attempt.
        while !unsafe { cbm_http_server_free(self.raw) } {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }
}
fn status(reply: &str) -> i32 {
    reply
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap()
}
fn body(reply: &str) -> &str {
    reply.split_once("\r\n\r\n").unwrap().1
}
fn doc(reply: &str) -> Value {
    serde_json::from_str(body(reply)).unwrap()
}
fn serve(test: impl FnOnce(&Running)) {
    isolated(|_| test(&Running::new()))
}

#[test]
fn ui_server_unknown_path_404() {
    serve(|s| {
        let r = s.get("/definitely/not/here", 404);
        assert!(
            r.contains("Connection: close") && r.contains("Content-Length:")
        );
    })
}
#[test]
fn ui_server_process_kill_route_is_unavailable() {
    serve(|s| {
        assert!(
            !s.post("/api/process-kill", r#"{"pid":2147483646}"#, 404)
                .contains("\"killed\"")
        )
    })
}
#[test]
fn ui_server_process_measurements_declare_platform_semantics() {
    serve(|s| {
        let r = s.get("/api/processes", 200);
        let fields = if cfg!(windows) {
            ["seconds", "working_set", "working_set"]
        } else {
            ["percent", "resident", "peak_resident"]
        };
        for (key, value) in ["cpu_unit", "memory_kind", "self_memory_kind"]
            .into_iter()
            .zip(fields)
        {
            assert!(r.contains(&format!("\"{key}\":\"{value}\"")));
        }
        assert!(
            r.contains("\"self_memory_available\":")
                && r.contains("\"self_pid\":")
        );
    })
}
#[test]
fn ui_server_root_without_embedded_assets_is_not_found() {
    serve(|s| {
        let r = s.get("/", 404);
        assert!(r.contains("no frontend embedded"));
        assert!(!r.contains("Retry-After"));
    })
}
#[test]
fn ui_server_same_origin_request_is_allowed() {
    serve(|s| {
        let port = s.port;
        let r=s.request(&format!("OPTIONS /rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\r\n"),204);
        assert!(r.contains(&format!(
            "Access-Control-Allow-Origin: http://127.0.0.1:{port}"
        )));
    })
}
#[test]
fn ui_server_rejects_foreign_and_null_origins() {
    serve(|s| {
        let port = s.port;
        let r=s.request(&format!("OPTIONS /rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://evil.example.com\r\n\r\n"),403);
        assert!(!r.contains("Access-Control-Allow-Origin"));
        for origin in ["null", &format!("http://127.0.0.1:{port}")] {
            s.request(&format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: {origin}\r\n\r\n"),403);
        }
        let data = r#"{"project":"victim","content":"poison"}"#;
        s.request(&format!("POST /api/adr HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://evil.example.com\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{data}",data.len()),403);
    })
}
#[test]
fn ui_server_mutations_require_json_content_type() {
    serve(|s| {
        let data = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#;
        for (header, code) in [
            ("Content-Type: text/plain\r\n", 415),
            ("", 415),
            ("Content-Type: application/json; charset=utf-8\r\n", 200),
        ] {
            s.request(&format!("POST /rpc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{header}Content-Length: {}\r\n\r\n{data}",s.port,data.len()),code);
        }
    })
}
#[test]
fn ui_server_rpc_rejects_duplicate_adr_arguments() {
    serve(|s| {
        for (params, code) in [
            (r#"{"name":"manage_adr"}"#, 200),
            (
                r#"{"name":"manage_adr","arguments":{"mode":"update"},"arguments":{"mode":"get"}}"#,
                403,
            ),
            (
                r#"{"name":"manage_adr","arguments":{"mode":"get"},"arguments":{"mode":"update"}}"#,
                403,
            ),
        ] {
            s.post("/rpc",&format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#),code);
        }
    })
}
#[test]
fn ui_server_rpc_allows_only_ui_read_tools() {
    serve(|s| {
        let rpc = |id, name: &str, args: &str, code| {
            s.post("/rpc",&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#),code)
        };
        for name in [
            "list_projects",
            "get_code_snippet",
            "get_graph_schema",
            "search_graph",
            "search_code",
            "trace_path",
            "trace_call_path",
            "get_architecture",
            "query_graph",
            "detect_changes",
            "check_index_coverage",
            "index_status",
        ] {
            assert!(rpc(1, name, "{}", 200).contains("\"jsonrpc\""));
        }
        for name in ["delete_project", "ingest_traces", "index_repository"] {
            rpc(2, name, "{}", 403);
        }
        for (args, code) in [
            ("{}", 200),
            (r#"{"mode":"get"}"#, 200),
            (r#"{"mode":"sections"}"#, 200),
            (r#"{"mode":"update"}"#, 403),
            (r#"{"mode":"store"}"#, 403),
            (r#"{"mode":1}"#, 403),
            (r#"{"mode":"get","mode":"update"}"#, 403),
        ] {
            rpc(5, "manage_adr", args, code);
        }
        s.post(
            "/rpc",
            r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{}}"#,
            403,
        );
        s.post("/rpc",r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_projects","name":"delete_project","arguments":{}}}"#,403);
    })
}
#[test]
fn ui_server_atlas_routes_are_wired() {
    serve(|s| {
        for route in [
            "tree",
            "symbol",
            "flows",
            "flow",
            "metrics",
            "trace",
            "scent",
            "bridges",
            "blast",
            "handout",
            "why",
            "who",
            "symbol-history",
            "impact-analysis",
        ] {
            s.get(&format!("/api/{route}"), 400);
        }
    })
}
#[test]
fn ui_server_oversized_body_rejected() {
    serve(|s| {
        s.request(&format!("POST /rpc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",s.port,RPC_BODY_MAX+1),413);
    })
}
#[test]
fn ui_server_encoded_slash_not_routed() {
    serve(|s| {
        assert!(!s.get("/api%2Fbrowse?path=/tmp", 404).contains("\"dirs\""))
    })
}
#[test]
fn ui_server_nul_in_target_rejected() {
    serve(|s| {
        s.get("/a%00b", 400);
    })
}
#[test]
fn ui_server_browse_traversal_probe() {
    serve(|s| {
        let r=s.send(&format!("GET /api/browse?path=%2Ftmp%2F..%2F..%2Fprivate HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",s.port));
        assert!(matches!(status(&r), 200 | 400 | 403));
        assert!(body(&r).starts_with('{'));
    })
}
#[test]
fn ui_server_rejects_non_loopback_host() {
    serve(|s| {
        s.request("GET / HTTP/1.1\r\nHost: evil.example.com\r\n\r\n", 403);
        s.request("GET / HTTP/1.1\r\n\r\n", 400);
        let port = s.port;
        for host in ["127.0.0.1", "localhost", "[::1]"] {
            s.request(&format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"), 403);
            s.request(&format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://{host}\r\n\r\n"),403);
        }
        s.request(
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", port + 1),
            403,
        );
        let r =
            s.send(&format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));
        assert!(!matches!(status(&r), 400 | 403));
    })
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_config_open(cache: *const c_char) -> *mut c_void;
    fn cbm_config_set(
        cfg: *mut c_void,
        key: *const c_char,
        value: *const c_char,
    ) -> i32;
    fn cbm_config_close(cfg: *mut c_void);
    fn cbm_log_set_level(level: i32);
    fn cbm_log_set_format(format: i32);
    fn cbm_log_set_sink_ex(
        sink: Option<unsafe extern "C" fn(*const c_char)>,
        mode: i32,
    );
}
fn language(s: &Running, accept: &str) {
    let r=s.request(&format!("GET /api/ui-config HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept-Language: {accept}\r\n\r\n",s.port),200);
    assert!(r.contains("\"lang\":\"zh\""));
}
#[test]
fn ui_server_ui_config_detects_zh_accept_language() {
    serve(|s| language(s, "zh-CN,zh;q=0.9,en;q=0.8"))
}
#[test]
fn ui_server_ui_config_includes_serving_version_issue1820() {
    serve(|s| {
        assert!(s.get("/api/ui-config", 200).contains("\"version\":\"dev\""))
    })
}
#[test]
fn ui_server_ui_config_prefers_config_lang() {
    isolated(|root| {
        let cache = CString::new(root.join("cache").to_str().unwrap()).unwrap();
        // SAFETY: All strings outlive the config operation and this test owns the handle.
        unsafe {
            let cfg = cbm_config_open(cache.as_ptr());
            assert!(!cfg.is_null());
            assert_eq!(
                cbm_config_set(cfg, c"ui-lang".as_ptr(), c"zh".as_ptr()),
                0
            );
            cbm_config_close(cfg);
        }
        language(&Running::new(), "en-US,en;q=0.9");
    })
}
#[test]
fn ui_server_slow_request_hits_deadline() {
    serve(|s| {
        // SAFETY: The server remains live through both requests.
        unsafe { cbm_http_server_set_recv_deadline_ms(s.raw, 300) };
        let r = s.send("GET /api");
        if !r.is_empty() {
            assert_eq!(status(&r), 408);
        }
        s.get("/definitely/not/here", 404);
    })
}
#[test]
fn ui_server_access_log_redacts_query() {
    isolated(|_| {
        static LOG: Mutex<String> = Mutex::new(String::new());
        unsafe extern "C" fn capture(line: *const c_char) {
            // SAFETY: The logger supplies a C string for this callback.
            let line = unsafe { CStr::from_ptr(line) }.to_string_lossy();
            LOG.lock().unwrap().push_str(&line);
        }
        // SAFETY: This child owns its logging configuration and the callback is static.
        unsafe {
            cbm_log_set_level(0);
            cbm_log_set_format(0);
            cbm_log_set_sink_ex(Some(capture), 0);
        }
        Running::new().get("/definitely/not/here?token=secret", 404);
        // SAFETY: The server has stopped, so remove its sink.
        unsafe {
            cbm_log_set_sink_ex(None, 0);
        }
        let log = LOG.lock().unwrap();
        for field in [
            "msg=http.request",
            "component=graph_ui",
            "method=GET",
            "path=/definitely/not/here",
            "status=404",
        ] {
            assert!(log.contains(field), "{log}");
        }
        assert!(!log.contains("token") && !log.contains("secret"));
    })
}
#[test]
fn ui_server_stop_joins_cleanly() {
    isolated(|_| drop(Running::new()))
}
#[test]
fn ui_server_free_refuses_active_loop() {
    isolated(|_| {
        let mut s = Running::new();
        assert!(
            !s.send(&format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                s.port
            ))
            .is_empty()
        );
        // SAFETY: Only the second free, after the join, can take ownership.
        unsafe {
            assert!(!cbm_http_server_free(s.raw));
            s.stop();
            assert!(cbm_http_server_free(s.raw));
        }
        std::mem::forget(s);
    })
}
#[test]
fn ui_server_free_refuses_scheduled_run_before_child_starts() {
    isolated(|_| {
        let raw = cbm_http_server_new(0);
        assert!(!raw.is_null());
        // SAFETY: We own this scheduled run and cancel it before the final free.
        unsafe {
            assert!(cbm_http_server_schedule_run(raw));
            assert!(!cbm_http_server_free(raw));
            assert!(cbm_http_server_cancel_scheduled_run(raw));
            assert!(cbm_http_server_free(raw));
        }
    })
}
#[test]
fn ui_server_stop_interrupts_partial_request_within_one_second() {
    isolated(|_| {
        let mut s = Running::new();
        // SAFETY: The server remains live until we stop and drop it.
        unsafe { cbm_http_server_set_recv_deadline_ms(s.raw, 3000) };
        let mut client = s.connect();
        write!(
            client,
            "GET /api/logs HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
            s.port
        )
        .unwrap();
        let begin = Instant::now();
        // SAFETY: This is an atomic activity read on a live server.
        while unsafe { cbm_http_server_activity_for_test(s.raw) } != 1 {
            assert!(begin.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (elapsed, fired) = thread::scope(|scope| {
            let socket = &client;
            let watchdog = scope.spawn(move || {
                if matches!(
                    wait.recv_timeout(Duration::from_secs(10)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    let _ = socket.shutdown(Shutdown::Both);
                    return true;
                }
                false
            });
            let start = Instant::now();
            s.stop();
            let elapsed = start.elapsed();
            drop(done);
            (elapsed, watchdog.join().unwrap())
        });
        let _ = client.shutdown(Shutdown::Both);
        drop(client);
        // The worker has joined. Bypass Drop's retries even if the first free fails.
        let server = std::mem::ManuallyDrop::new(s);
        // SAFETY: This is the only free of the stopped server.
        assert!(unsafe { cbm_http_server_free(server.raw) });
        assert!(!fired, "stop watchdog fired");
        assert!(elapsed < Duration::from_secs(1));
    })
}
#[test]
fn ui_server_list_projects_responds_under_watchdog() {
    serve(|s| {
        let reply=s.post("/rpc",r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#,200);
        assert!(reply.contains("\"jsonrpc\""));
    })
}
use crate::{
    store_adr_ffi::*,
    store_fixture::{TestStore, cbm_store_upsert_project},
    store_projects_ffi::{
        Project, cbm_project_free_fields, cbm_store_get_project,
    },
};
fn c(value: &str) -> CString {
    CString::new(value).unwrap()
}
fn db(root: &Path, name: &str) -> PathBuf {
    root.join("cache").join(format!("{name}.db"))
}
#[repr(C)]
struct WatchStatus {
    registered: bool,
    running: bool,
}
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_watcher_new(
        store: *mut c_void,
        index: Option<
            unsafe extern "C" fn(
                *const c_char,
                *const c_char,
                *mut c_void,
            ) -> i32,
        >,
        context: *mut c_void,
    ) -> *mut c_void;
    fn cbm_watcher_free(watcher: *mut c_void);
    fn cbm_watcher_watch(
        watcher: *mut c_void,
        p: *const c_char,
        root: *const c_char,
    ) -> bool;
    fn cbm_watcher_watch_count(watcher: *mut c_void) -> i32;
    fn cbm_watcher_unwatch(watcher: *mut c_void, p: *const c_char);
    fn cbm_watcher_run(watcher: *mut c_void, ms: i32) -> i32;
    fn cbm_watcher_project_status(
        watcher: *mut c_void,
        p: *const c_char,
    ) -> WatchStatus;
    fn cbm_watcher_stop(watcher: *mut c_void);
}
struct Watch {
    raw: *mut c_void,
    _store: TestStore,
}
impl Watch {
    fn new() -> Self {
        let store = TestStore::memory();
        // SAFETY: Store outlives the watcher and there is no callback.
        let raw =
            unsafe { cbm_watcher_new(store.0.cast(), None, ptr::null_mut()) };
        assert!(!raw.is_null());
        Self { raw, _store: store }
    }
    fn add(&self, name: &str, path: &Path) {
        // SAFETY: The watcher copies both strings before returning.
        assert!(unsafe {
            cbm_watcher_watch(
                self.raw,
                c(name).as_ptr(),
                c(path.to_str().unwrap()).as_ptr(),
            )
        });
        assert_eq!(self.count(), 1);
    }
    fn count(&self) -> i32 {
        // SAFETY: This watcher is live until Drop.
        unsafe { cbm_watcher_watch_count(self.raw) }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: All users have stopped before the watcher and store drop.
        unsafe { cbm_watcher_free(self.raw) }
    }
}
struct Guard {
    allow: bool,
    begins: Mutex<Vec<String>>,
    ends: Mutex<Vec<String>>,
}
unsafe extern "C" fn begin(ctx: *mut c_void, p: *const c_char) -> bool {
    // SAFETY: Server borrows guard until join. Callback strings live through this call.
    unsafe {
        let g = &*ctx.cast::<Guard>();
        g.begins
            .lock()
            .unwrap()
            .push(CStr::from_ptr(p).to_string_lossy().into_owned());
        g.allow
    }
}
unsafe extern "C" fn end(ctx: *mut c_void, p: *const c_char) {
    // SAFETY: Server borrows guard until join. Copy the callback's project.
    unsafe {
        (*ctx.cast::<Guard>())
            .ends
            .lock()
            .unwrap()
            .push(CStr::from_ptr(p).to_string_lossy().into_owned());
    }
}
impl Guard {
    fn new(allow: bool) -> Self {
        Self {
            allow,
            begins: Mutex::default(),
            ends: Mutex::default(),
        }
    }
    fn install(&self, s: *mut Server) {
        // SAFETY: Tests keep the guard at a stable address until the worker has joined.
        unsafe {
            cbm_http_server_set_project_mutation_guard(
                s,
                Some(begin),
                Some(end),
                ptr::from_ref(self).cast_mut().cast(),
            )
        }
    }
    fn check(&self, name: &str) {
        assert_eq!(*self.begins.lock().unwrap(), [name]);
        let ends = self.ends.lock().unwrap();
        if self.allow {
            assert_eq!(*ends, [name]);
        } else {
            assert!(ends.is_empty());
        }
    }
}
fn adr(name: &str, allow: bool) {
    isolated(|root| {
        let original = "original architecture";
        let path = db(root, name);
        let project = c(name);
        if !allow {
            let store = TestStore::open(&path);
            // SAFETY: Inputs live until the store has copied them.
            assert_eq!(
                unsafe {
                    cbm_store_adr_store(
                        store.0,
                        project.as_ptr(),
                        c(original).as_ptr(),
                    )
                },
                0
            );
        }
        let content = if allow {
            "coordinated architecture"
        } else {
            "replacement architecture"
        };
        let guard = Guard::new(allow);
        let s = Running::start(false, |raw| guard.install(raw));
        let r = s.post(
            "/api/adr",
            &format!(r#"{{"project":"{name}","content":"{content}"}}"#),
            if allow { 200 } else { 423 },
        );
        guard.check(name);
        if allow {
            assert!(r.contains(r#"{"saved":true}"#));
        } else {
            assert!(r.contains("project is busy; retry after indexing"));
            let read = s.get(&format!("/api/adr?project={name}"), 200);
            assert!(
                read.contains("\"has_adr\":true") && read.contains(original)
            );
            guard.check(name);
        }
        drop(s);
        let store = TestStore::query(&path);
        let mut row = Adr::default();
        // SAFETY: The row owns the returned strings until explicitly freed.
        unsafe {
            assert_eq!(
                cbm_store_adr_get(store.0, project.as_ptr(), &mut row),
                0
            );
            assert!(!row.fields[1].is_null());
            assert_eq!(
                CStr::from_ptr(row.fields[1]).to_str().unwrap(),
                if allow { content } else { original }
            );
            cbm_store_adr_free(&mut row);
        }
    })
}
/// The record has a file of its own, so saving it leaves the index in delete
/// mode. The switch to WAL mode would fail while another program reads.
#[test]
fn ui_server_saves_adr_while_the_index_is_read() {
    isolated(|root| {
        let path = db(root, "ui-adr-read");
        drop(TestStore::open(&path));
        let index = rusqlite::Connection::open(&path).unwrap();
        index.pragma_update(None, "journal_mode", "DELETE").unwrap();
        let mut query = index.prepare("SELECT name FROM sqlite_master").unwrap();
        let mut rows = query.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        let s = Running::start(false, |_| {});
        let r = s.post(
            "/api/adr",
            r###"{"project":"ui-adr-read","content":"## PURPOSE"}"###,
            200,
        );
        assert!(r.contains(r#"{"saved":true}"#), "{r}");
        assert!(
            s.get("/api/adr?project=ui-adr-read", 200)
                .contains("## PURPOSE")
        );
        // Byte 18 of an SQLite file is 1 in delete mode and 2 in WAL mode.
        assert_eq!(fs::read(&path).unwrap()[18], 1);
    });
}

#[test]
fn ui_server_adr_mutation_guard_busy_preserves_existing_adr() {
    adr("ui-guard-adr-busy", false)
}
#[test]
fn ui_server_adr_mutation_guard_balances_success() {
    adr("ui-guard-adr-success", true)
}

fn delete(
    name: &str,
    watch: bool,
    guard: Option<bool>,
    sidecars: bool,
    code: i32,
) {
    isolated(|root| {
        let watcher = Watch::new();
        let path = db(root, name);
        let wal = path.with_extension("db-wal");
        let shm = path.with_extension("db-shm");
        if matches!(code, 200 | 423) {
            fs::write(&path, "test db").unwrap();
        }
        if code == 500 {
            fs::create_dir(&path).unwrap();
        }
        if sidecars {
            fs::write(&wal, "wal").unwrap();
            fs::write(&shm, "shm").unwrap();
        }
        if watch {
            watcher.add(name, &root.join("root"));
        }
        let guard = guard.map(Guard::new);
        let s = Running::start(false, |raw| {
            if watch {
                // SAFETY: The watcher stays alive until after server shutdown.
                unsafe { cbm_http_server_set_watcher(raw, watcher.raw) };
            }
            if let Some(g) = &guard {
                g.install(raw);
            }
        });
        let query = if code == 400 {
            String::new()
        } else {
            format!("?name={}", name.replace('/', "%2F"))
        };
        let r=s.request(&format!("DELETE /api/project{query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",s.port),code);
        let expected = match code {
            200 => r#"{"deleted":true}"#,
            400 => r#"{"error":"missing name"}"#,
            404 => r#"{"error":"project not found"}"#,
            423 => "project is busy; retry after indexing",
            500 => r#"{"error":"failed to delete"}"#,
            _ => unreachable!(),
        };
        assert!(r.contains(expected), "{r}");
        if let Some(g) = &guard {
            g.check(name);
        }
        assert_eq!(path.exists(), matches!(code, 423 | 500));
        if sidecars {
            assert_eq!(wal.exists(), code == 423);
            assert_eq!(shm.exists(), code == 423);
        }
        assert_eq!(
            watcher.count(),
            i32::from(matches!(code, 400 | 423 | 500) || name == "bad/name")
        );
    })
}
#[test]
fn ui_server_delete_mutation_guard_busy_preserves_project() {
    delete("ui-guard-delete-busy", true, Some(false), true, 423)
}
#[test]
fn ui_server_delete_mutation_guard_balances_success() {
    delete("ui-guard-delete-success", true, Some(true), false, 200)
}
#[test]
fn ui_server_delete_project_unwatches_after_delete() {
    delete("ui-delete-watch", true, None, true, 200)
}
#[test]
fn ui_server_delete_project_unwatches_missing_db() {
    delete("ui-delete-missing", true, None, false, 404)
}
#[test]
fn ui_server_delete_project_no_watcher_still_deletes() {
    delete("ui-delete-no-watcher", false, None, false, 200)
}
#[test]
fn ui_server_delete_project_missing_name_keeps_watch() {
    delete("ui-delete-still-watched", true, None, false, 400)
}
#[test]
fn ui_server_delete_project_invalid_name_keeps_watch() {
    delete("bad/name", true, None, false, 404)
}
#[test]
fn ui_server_delete_project_unlink_failure_keeps_watch() {
    delete("ui-delete-unlink-fails", true, None, false, 500)
}
fn health(
    s: &Running,
    project: &str,
    state: &str,
    time: Option<&str>,
    registered: bool,
    running: bool,
) {
    let r = doc(&s.get(&format!("/api/project-health?name={project}"), 200));
    assert_eq!(r["status"], state);
    assert_eq!(r.get("indexed_at"), Some(&json!(time)));
    assert_eq!(r["watch_registered"], registered);
    assert_eq!(r["watcher_running"], running);
    if state == "healthy" {
        assert_eq!(r["nodes"], 0);
        assert_eq!(r["edges"], 0);
        assert!(r["size_bytes"].as_u64().unwrap() > 0);
    }
}
#[test]
fn ui_server_project_health_timestamp_and_no_watcher() {
    isolated(|root| {
        let store = TestStore::open(&db(root, "health-indexed"));
        let name = c"health-indexed".as_ptr();
        let mut row = Project::default();
        // SAFETY: Copy the timestamp before releasing the owned row.
        let time = unsafe {
            assert_eq!(
                cbm_store_upsert_project(
                    store.0,
                    name,
                    c(root.join("root").to_str().unwrap()).as_ptr()
                ),
                0
            );
            assert_eq!(cbm_store_get_project(store.0, name, &mut row), 0);
            assert!(!row.indexed_at.is_null());
            let value =
                CStr::from_ptr(row.indexed_at).to_str().unwrap().to_owned();
            cbm_project_free_fields(&mut row);
            value
        };
        assert!(!time.is_empty());
        drop(store);
        let bad = db(root, "health-unreadable");
        fs::create_dir(&bad).unwrap();
        assert!(bad.exists());
        // SAFETY: The query opens a directory path and is expected to fail.
        assert!(
            unsafe {
                crate::store_handle_ffi::cbm_store_open_path_query(
                    c(bad.to_str().unwrap()).as_ptr(),
                )
            }
            .is_null()
        );
        let s = Running::new();
        health(&s, "health-indexed", "healthy", Some(&time), false, false);
        health(&s, "health-missing", "missing", None, false, false);
        health(&s, "health-unreadable", "corrupt", None, false, false);
    })
}
#[test]
fn ui_server_project_health_live_watcher_state() {
    isolated(|root| {
        let watcher = Watch::new();
        watcher.add("health-watched", &root.join("root/absent"));
        // SAFETY: The watcher outlives the server and its worker is joined before drop.
        unsafe {
            let s = Running::start(false, |raw| {
                cbm_http_server_set_watcher(raw, watcher.raw)
            });
            let check = |running| {
                health(&s, "health-watched", "missing", None, true, running);
                health(&s, "health-other", "missing", None, false, running);
            };
            check(false);
            let handle = watcher.raw as usize;
            struct StopOnDrop<'a>(&'a Watch);
            impl Drop for StopOnDrop<'_> {
                fn drop(&mut self) {
                    // SAFETY: The scope joins the worker before the watcher can drop.
                    unsafe { cbm_watcher_stop(self.0.raw) };
                }
            }
            thread::scope(|scope| {
                scope.spawn(move || cbm_watcher_run(handle as *mut c_void, 10));
                let stop = StopOnDrop(&watcher);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cbm_watcher_project_status(watcher.raw, ptr::null())
                    .running
                {
                    assert!(Instant::now() < deadline);
                    thread::yield_now();
                }
                check(true);
                drop(stop);
                health(&s, "health-watched", "missing", None, true, false);
            });
            cbm_watcher_unwatch(watcher.raw, c"health-watched".as_ptr());
            health(&s, "health-watched", "missing", None, false, false);
        }
    })
}
#[test]
fn ui_server_readiness_proof_is_exact_and_generation_bound() {
    isolated(|_| {
        let challenge =
            "202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f";
        let path = format!("/__cbm/ui-readiness?challenge={challenge}");
        Running::new().get(&path, 503);
        let secret = std::array::from_fn(|i| i as u8);
        // SAFETY: The complete fixed-size secret is copied before startup.
        let s = Running::start(false, |raw| unsafe {
            cbm_http_server_set_readiness_secret(raw, &secret)
        });
        let r = s.get(&path, 200);
        assert_eq!(
            body(&r),
            "62215de7bddcea7e2c4047ff6bb94f8d18262fc8b3f3648134bb7d44158ff84d"
        );
        assert!(
            r.contains("Content-Type: text/plain; charset=utf-8")
                && r.contains("Cache-Control: no-store")
        );
        s.get(&path.replace("2a", "2A"), 400);
        s.get(&format!("{path}&extra=1"), 400);
        s.get("/__cbm/ui-readiness", 400);
    })
}

#[derive(Default)]
struct Executor {
    calls: Mutex<Vec<(String, String)>>,
    block: AtomicBool,
}
unsafe extern "C" fn index(
    ctx: *mut c_void,
    root: *const c_char,
    name: *const c_char,
) -> i32 {
    // SAFETY: The test keeps the executor alive until shutdown and both strings are callback inputs.
    unsafe {
        let executor = &*ctx.cast::<Executor>();
        let text = |p: *const c_char| {
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        executor
            .calls
            .lock()
            .unwrap()
            .push((text(root), text(name)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while executor.block.load(Ordering::Acquire) && Instant::now() < deadline
        {
            thread::yield_now();
        }
    }
    0
}
impl Executor {
    fn server(&self) -> Running {
        // SAFETY: Each caller joins the server before releasing its executor.
        Running::start(false, |s| unsafe {
            cbm_http_server_set_index_executor(
                s,
                Some(index),
                ptr::from_ref(self).cast_mut().cast(),
            )
        })
    }
    fn wait(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.calls.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(self.calls.lock().unwrap().len(), 1);
    }
}
// Use the same DOS and UNC spelling as the native index API on Windows.
fn canonical_root(path: &Path) -> Option<PathBuf> {
    let input = c(path.to_str().unwrap());
    let mut out = [0u8; ROOT_CAP];
    // SAFETY: The input lives through the call and the output has ROOT_CAP bytes.
    let ok = unsafe {
        cbm_canonical_path(input.as_ptr(), out.as_mut_ptr().cast(), out.len())
    };
    (ok != 0).then(|| {
        PathBuf::from(
            CStr::from_bytes_until_nul(&out).unwrap().to_str().unwrap(),
        )
    })
}
fn probe(path: &Path, name: &str, code: i32) -> (String, String) {
    let executor = Executor::default();
    let s = executor.server();
    let data = json!({"root_path":path,"project_name":name}).to_string();
    let reply = s.post("/api/index", &data, code);
    if code == 202 {
        executor.wait();
    }
    let state = s.get("/api/index-status", 200);
    drop(s);
    let calls = executor.calls.lock().unwrap();
    if code == 202 {
        let canonical = canonical_root(path).unwrap();
        assert_eq!(
            calls.as_slice(),
            [(canonical.to_str().unwrap().to_owned(), name.to_owned())]
        );
    } else {
        assert!(calls.is_empty());
        assert_eq!(body(&state), "[]");
    }
    (reply, state)
}
#[test]
fn ui_server_routes_indexing_through_joinable_daemon_executor() {
    isolated(|root| {
        probe(root, "ui-project", 202);
    })
}
#[test]
fn ui_server_free_never_joins_active_index_worker() {
    isolated(|root| {
        let executor = Executor::default();
        executor.block.store(true, Ordering::Release);
        let mut s = executor.server();
        s.post(
            "/api/index",
            &json!({"root_path":root,"project_name":"blocked"}).to_string(),
            202,
        );
        executor.wait();
        s.stop();
        let start = Instant::now();
        // SAFETY: The blocked worker keeps the server live until the release below.
        assert!(!unsafe { cbm_http_server_free(s.raw) });
        assert!(start.elapsed() < Duration::from_secs(1));
        executor.block.store(false, Ordering::Release);
        drop(s);
    })
}
#[test]
fn ui_server_index_start_refuses_root_outside_allowed() {
    with_env(
        |cmd, root| {
            cmd.env(
                "CBM_ALLOWED_ROOT",
                canonical_root(root).unwrap().join("allowed"),
            );
        },
        |root| {
            for part in ["allowed", "outside"] {
                fs::create_dir(root.join(part)).unwrap();
            }
            let (reply, _) =
                probe(&root.join("allowed/../outside"), "bound", 403);
            assert!(reply.contains("outside the allowed root"));
        },
    )
}
#[test]
fn ui_server_index_start_stores_resolved_root() {
    with_env(
        |cmd, root| {
            cmd.env(
                "CBM_ALLOWED_ROOT",
                canonical_root(root).unwrap().join("allowed"),
            );
        },
        |root| {
            let inner = root.join("allowed/inner");
            fs::create_dir_all(&inner).unwrap();
            let request = inner.join("..");
            let resolved = canonical_root(&request).unwrap();
            assert_ne!(request, resolved);
            let (reply, state) = probe(&request, "resolved", 202);
            let escaped = json!(resolved);
            assert!(reply.contains(&format!("\"path\":{escaped}}}")));
            assert!(state.contains(&format!("\"path\":{escaped},\"error\"")));
        },
    )
}
#[test]
fn ui_server_index_start_long_root_not_truncated() {
    isolated(|root| {
        let mut path = root.to_path_buf();
        while path.as_os_str().len() < 1400 {
            path.push("d".repeat(200));
        }
        let created = fs::create_dir_all(&path).is_ok();
        let resolved = canonical_root(&path);
        #[cfg(target_os = "linux")]
        assert!(created && resolved.is_some());
        if created && let Some(full) = resolved {
            assert!(full.as_os_str().len() > 1023);
            probe(&path, "long", 202);
        } else {
            probe(&path, "long", 400);
        }
    })
}
#[test]
fn ui_server_index_start_reply_escapes_path() {
    isolated(|root| {
        let path = root.join(if cfg!(windows) { "plain" } else { "q\"uote" });
        fs::create_dir(&path).unwrap();
        let (reply, _) = probe(&path, "quoted", 202);
        let r = doc(&reply);
        assert_eq!(r["path"], json!(canonical_root(&path).unwrap()));
        assert!(r["slot"].as_i64().unwrap() >= 0);
    })
}
#[test]
fn ui_server_browse_non_ascii_directory() {
    isolated(|root| {
        let base = root.join("root");
        fs::create_dir_all(base.join("道具箱/Percy")).unwrap();
        let s = Running::new();
        let path = format!("/api/browse?path={}", base.display());
        assert!(
            s.get(&format!("{path}/%E9%81%93%E5%85%B7%E7%AE%B1"), 200)
                .contains("\"Percy\"")
        );
        assert!(s.get(&path, 200).contains("道具箱"));
    })
}
#[test]
fn ui_server_browse_wide_dir_no_overflow() {
    isolated(|root| {
        let dir = root.join("root");
        for i in 0..250 {
            fs::create_dir(dir.join(format!("{}{i:03}", "a".repeat(239))))
                .unwrap();
        }
        Running::new().get(&format!("/api/browse?path={}", dir.display()), 200);
    })
}
unsafe extern "C" {
    fn cbm_ui_log_append(line: *const c_char);
    fn cbm_atlas_metrics_cache_clear();
    fn cbm_atlas_flows_cache_clear();
    fn cbm_layout_regions_cache_clear();
    fn cbm_atlas_metrics_json(s: *mut c_void, p: *const c_char) -> *mut c_char;
    fn cbm_alloc(class: i32, bytes: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
    fn cbm_mem_class_live_blocks(class: i32) -> usize;
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
}
#[test]
fn ui_server_logs_escape_dense_no_overflow() {
    isolated(|_| {
        let line = c(&"\"\\".repeat(256)[..511]);
        for _ in 0..500 {
            // SAFETY: The ring copies this live NUL terminated input.
            unsafe { cbm_ui_log_append(line.as_ptr()) };
        }
        Running::new().get("/api/logs?lines=500", 200);
    })
}
fn job_table(whole: bool) {
    isolated(|root| {
        let mut expected = Vec::new();
        let executor = Executor::default();
        executor.block.store(true, Ordering::Release);
        let s = executor.server();
        for i in 0..4 {
            let mut path = root.join(i.to_string());
            if whole {
                let target = if cfg!(windows) {
                    200
                } else if cfg!(target_os = "macos") {
                    928
                } else {
                    3936
                };
                while path.as_os_str().len() < target {
                    let left = target - path.as_os_str().len();
                    assert!(left >= 2);
                    path.push("d".repeat(if left == 202 {
                        199
                    } else {
                        200.min(left - 1)
                    }));
                }
                assert_eq!(path.as_os_str().len(), target);
            } else {
                while path.as_os_str().len() < 520 {
                    path.push("d".repeat(199));
                }
            }
            fs::create_dir_all(&path).unwrap();
            expected.push(json!(canonical_root(&path).unwrap()));
            s.post(
                "/api/index",
                &json!({"root_path":path,"project_name":format!("p{i}")})
                    .to_string(),
                202,
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while executor.calls.lock().unwrap().len() != i + 1 {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            if i == 3 || whole && i == 0 {
                let r = s.get("/api/index-status", 200);
                if whole {
                    let items = doc(&r);
                    let array = items.as_array().unwrap();
                    assert_eq!(array.len(), i + 1);
                    for item in array {
                        let slot = item["slot"].as_u64().unwrap() as usize;
                        assert_eq!(item["path"], expected[slot]);
                    }
                }
            }
        }
        executor.block.store(false, Ordering::Release);
    })
}
#[test]
fn ui_server_index_status_long_paths_no_overflow() {
    job_table(false)
}
#[test]
fn ui_server_index_status_long_roots_render_whole() {
    job_table(true)
}
#[test]
fn ui_server_configuration_is_atomic_and_origin_protected() {
    serve(|s| {
        let r = s.get("/api/config", 200);
        assert!(r.contains("Cache-Control: no-store"));
        let config = doc(&r);
        let revision = config["revision"].as_str().unwrap();
        let data = format!(
            r#"{{"revision":"{revision}","changes":{{"auto_index":"true"}}}}"#
        );
        for (header, code) in [
            (
                "Origin: http://foreign.example\r\nContent-Type: application/json",
                403,
            ),
            ("Content-Type: text/plain", 415),
        ] {
            s.request(&format!("POST /api/config HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{header}\r\nContent-Length: {}\r\n\r\n{data}",s.port,data.len()),code);
        }
        s.post("/api/config", &data, 200);
        s.post("/api/config", &data, 409);
        s.get("/api/config-extra", 404);
    })
}
fn usage() -> (usize, usize) {
    // SAFETY: Zero selects the OTHER allocator class.
    unsafe { (cbm_mem_class_live_blocks(0), cbm_mem_class_live_bytes(0)) }
}
#[test]
fn ui_server_retained_cache_memory_is_flushed_before_thread_exit() {
    isolated(|root| {
        // SAFETY: This child owns the caches and server, and returns each OTHER allocation once.
        unsafe {
            cbm_atlas_metrics_cache_clear();
            cbm_atlas_flows_cache_clear();
            cbm_layout_regions_cache_clear();
            let store = TestStore::open(&db(root, "http-memory"));
            let p = c"http-memory".as_ptr();
            assert_eq!(cbm_store_upsert_project(store.0, p, c"".as_ptr()), 0);
            let warm = cbm_atlas_metrics_json(store.0.cast(), p);
            assert!(!warm.is_null());
            cbm_free(0, warm.cast());
            cbm_atlas_metrics_cache_clear();
            cbm_layout_regions_cache_clear();
            drop(store);
            let sentinel = cbm_alloc(0, 64);
            assert!(!sentinel.is_null());
            let mut before = (0, 0);
            let mut s = Running::start(false, |_| before = usage());
            s.get("/api/metrics?project=http-memory", 200);
            s.get("/missing-memory-probe", 404);
            let retained = usage();
            s.stop();
            cbm_atlas_metrics_cache_clear();
            cbm_atlas_flows_cache_clear();
            cbm_layout_regions_cache_clear();
            let after = usage();
            assert!(cbm_http_server_free(s.raw));
            std::mem::forget(s);
            cbm_free(0, sentinel);
            assert!(retained.0 > before.0);
            assert_eq!(after, before);
        }
    })
}

use crate::store_fixture::cbm_store_upsert_node;
use crate::store_rows::{Edge, Node};
unsafe extern "C" {
    fn cbm_store_insert_edge(s: *mut c_void, edge: *const Edge) -> i64;
}
struct Graph {
    store: TestStore,
    project: CString,
}
impl Graph {
    fn new(root: &Path, name: &str, dir: &str) -> Self {
        let store = TestStore::open(&db(root, name));
        let project = c(name);
        // SAFETY: Both inputs are live for the upsert.
        assert_eq!(
            unsafe {
                cbm_store_upsert_project(
                    store.0,
                    project.as_ptr(),
                    c(dir).as_ptr(),
                )
            },
            0
        );
        Self { store, project }
    }
    fn node(
        &self,
        label: &str,
        name: impl Into<Vec<u8>>,
        qn: &str,
        file: &str,
        lines: (i32, i32),
        props: Option<&str>,
    ) -> i64 {
        let name = CString::new(name).unwrap();
        let qn = c(qn);
        let file = c(file);
        let label = c(label);
        let props = props.map(c);
        let row = Node {
            project: self.project.as_ptr(),
            label: label.as_ptr(),
            name: name.as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: file.as_ptr(),
            start_line: lines.0,
            end_line: lines.1,
            properties: props.as_ref().map_or(ptr::null(), |p| p.as_ptr()),
            ..Default::default()
        };
        // SAFETY: Input strings and the node are live through this call.
        let id = unsafe { cbm_store_upsert_node(self.store.0, &row) };
        assert!(id > 0);
        id
    }
    fn edge(&self, source: i64, target: i64, kind: &str, props: Option<&str>) {
        let kind = c(kind);
        let props = props.map(c);
        let row = Edge {
            id: 0,
            source,
            target,
            kind: kind.as_ptr(),
            project: self.project.as_ptr(),
            props: props.as_ref().map_or(ptr::null(), |p| p.as_ptr()),
        };
        // SAFETY: All edge fields borrow the strings above until insertion returns.
        assert!(unsafe { cbm_store_insert_edge(self.store.0, &row) } > 0);
    }
}
fn standalone(root: &Path) -> PathBuf {
    let path = db(root, "standalone");
    let store = TestStore::open(&path);
    // SAFETY: Both strings are static and the store is live.
    assert_eq!(
        unsafe {
            cbm_store_adr_store(
                store.0,
                c"standalone".as_ptr(),
                c"original ADR".as_ptr(),
            )
        },
        0
    );
    path
}
#[test]
fn ui_server_standalone_rejects_writes() {
    isolated(|root| {
        let path = standalone(root);
        let s = Running::start(true, |_| {});
        s.request(&format!("DELETE /api/project?name=standalone HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",s.port),404);
        s.post(
            "/api/adr",
            r#"{"project":"standalone","content":"replacement ADR"}"#,
            404,
        );
        for target in [
            "/api/config",
            "/api/index",
            "/api/repository-map?project=standalone",
            "/api/agent-events",
            "/api/ui-log",
        ] {
            s.post(target, "{}", 404);
        }
        for (i, params) in [
            r#"{"name":"manage_adr","arguments":{"mode":"update"}}"#,
            r#"{"name":"detect_changes","arguments":{"scope":"tests"}}"#,
            r#"{"name":"detect_changes","arguments":{"scope":"files"}}"#,
            r#"{"name":"detect_changes","arguments":{"scope":"impact"}}"#,
            r#"{"name":"detect_changes"}"#,
            r#"{"name":"list_projects"}"#,
        ]
        .iter()
        .enumerate()
        {
            s.post("/rpc",&format!(r#"{{"jsonrpc":"2.0","id":{},"method":"tools/call","params":{params}}}"#,i+1),if i==5{200}else{403});
        }
        drop(s);
        let store = TestStore::query(&path);
        let mut row = Adr::default();
        // SAFETY: The query owns the result fields until free.
        unsafe {
            assert_eq!(
                cbm_store_adr_get(store.0, c"standalone".as_ptr(), &mut row),
                0
            );
            assert!(!row.fields[1].is_null());
            assert_eq!(CStr::from_ptr(row.fields[1]), c"original ADR");
            cbm_store_adr_free(&mut row);
        }
        assert!(!db(root, "_config").exists());
    })
}
#[test]
fn ui_server_standalone_serves_project_readers() {
    isolated(|root| {
        standalone(root);
        Graph::new(root, "standalone", root.join("root").to_str().unwrap())
            .node(
                "Function",
                "entry",
                "standalone.reader.entry",
                "reader.c",
                (1, 3),
                Some("{}"),
            );
        let s = Running::start(true, |_| {});
        for (target, code, expected) in [
            (
                "/api/repository-map?project=standalone",
                200,
                "standalone.reader.entry",
            ),
            ("/api/adr?project=standalone", 200, "original ADR"),
            (
                "/api/impact-analysis?project=standalone",
                200,
                "A relative indexed file path is required",
            ),
            ("/api/layout?project=standalone", 200, "\"nodes\""),
            ("/api/repo-info?project=standalone", 200, "\"root_path\""),
            (
                "/api/trace?project=standalone",
                400,
                "missing from/to parameter",
            ),
            ("/api/flows?project=standalone", 200, "\"flows\""),
            ("/api/flow?project=standalone&id=999", 404, "unknown flow"),
            (
                "/api/project-health?name=standalone",
                200,
                "\"status\":\"healthy\"",
            ),
            ("/api/index-status", 200, "\r\n\r\n[]"),
            (
                "/api/repository-map-extra?project=standalone",
                404,
                "not found",
            ),
            ("/api/config", 404, "not found"),
            ("/api/logs", 404, "not found"),
        ] {
            assert!(s.get(target, code).contains(expected));
        }
        drop(s);
        for name in ["_config", "activity"] {
            assert!(!db(root, name).exists());
        }
    })
}
fn layout_seed(root: &Path, name: &str, linked: bool, missed: bool) {
    let mut g = Graph::new(root, name, "/tmp/layout");
    let mut ids = [0; 9];
    for (i, id) in ids.iter_mut().enumerate() {
        let node_name = if name == "raw" {
            [b"bad\x80".as_slice(), i.to_string().as_bytes()].concat()
        } else {
            format!("é{i}\x01").into_bytes()
        };
        let file =
            format!("src/{}/f{}.c", if i < 5 { "one" } else { "two" }, i % 5);
        let qn = if i == 8 {
            "__route__GET__/orders".to_owned()
        } else {
            format!("{name}.n{i}")
        };
        *id = g.node(
            if i == 8 { "Route" } else { "Function" },
            node_name,
            &qn,
            &file,
            (i as i32, 0),
            None,
        );
    }
    for i in 0..8 {
        g.edge(
            ids[i],
            ids[if i < 5 { (i + 1) % 5 } else { 5 + (i - 4) % 3 }],
            "CALLS",
            None,
        );
    }
    if linked {
        for (i, target) in ["api", "gone", "lone"].iter().enumerate() {
            g.edge(
                ids[i],
                ids[8],
                "CROSS_HTTP_CALLS",
                Some(&json!({"target_project":target}).to_string()),
            );
        }
    }
    if missed {
        let mut shadow = [0; 256];
        // SAFETY: The output buffer has the supplied length and receives a terminated name.
        unsafe {
            crate::store_coverage_ffi::cbm_store_coverage_shadow_project(
                shadow.as_mut_ptr(),
                shadow.len(),
                g.project.as_ptr(),
            );
            g.project = CStr::from_ptr(shadow.as_ptr()).to_owned();
            assert_eq!(
                cbm_store_upsert_project(
                    g.store.0,
                    g.project.as_ptr(),
                    c"/tmp/layout".as_ptr()
                ),
                0
            );
        }
        let p = g.project.to_str().unwrap();
        let folder = g.node(
            "Folder",
            "gené.sql",
            &format!("{p}.m0"),
            "src",
            (0, 0),
            None,
        );
        let file = g.node(
            "File",
            "gené.sql",
            &format!("{p}.m1"),
            "src/gen.sql",
            (0, 0),
            None,
        );
        g.edge(folder, file, "CONTAINS_FILE", None);
    }
}
#[test]
fn ui_layout_route_replies_are_pinned() {
    isolated(|root| {
        use sha2::{Digest, Sha256};
        let cases = [
            ("", 400, "{\"error\":\"missing project parameter\"}"),
            (
                "?project=",
                400,
                "{\"error\":\"missing project parameter\"}",
            ),
            (
                "?project=web%zz",
                400,
                "{\"error\":\"missing project parameter\"}",
            ),
            ("?project=../web", 404, "{\"error\":\"project not found\"}"),
            (
                "?project=none&scope=region:-1",
                404,
                "{\"error\":\"project not found\"}",
            ),
            (
                "?project=broken",
                200,
                "{\"nodes\":[],\"edges\":[],\"total_nodes\":0,\"cross_repo\":{\"status\":\"never_run\"},\"linked_projects\":[]}",
            ),
            (
                "?project=web&scope=region:-1",
                400,
                "{\"error\":\"invalid scope\"}",
            ),
            (
                "?project=web&scope=region:-1&graph=missed",
                400,
                "{\"error\":\"invalid scope\"}",
            ),
            (
                "?project=web&scope=region:99",
                404,
                "{\"error\":\"unknown region\"}",
            ),
            (
                "?project=raw&level=regions",
                500,
                "{\"error\":\"region computation failed\"}",
            ),
            (
                "?project=raw&scope=region:0",
                404,
                "{\"error\":\"unknown region\"}",
            ),
            (
                "?project=raw",
                200,
                "f750eab7bbdcade5cc74b96b7cf928e2283d2ec618785679bf677b9246586849",
            ),
            (
                "?project=web",
                200,
                "cb16cda8f64cc63b3df284ea22f530d102fc9d155c86e6ea7c0023128ae0dfa1",
            ),
            (
                "?project=web&max_nodes=4x",
                200,
                "04bbed64d7bfa03c0ec00805ba12468131fa5d93707e71004f392a48febde98f",
            ),
            (
                "?project=web&max_nodes=-4",
                200,
                "cb16cda8f64cc63b3df284ea22f530d102fc9d155c86e6ea7c0023128ae0dfa1",
            ),
            (
                "?project=web&max_nodes=4294967298",
                200,
                "b0ce99b73dfd5910dd04a0b37440ef607fc631067f606e0599b80db179b22e24",
            ),
            (
                "?project=web&graph=missed",
                200,
                "1754485becc42642a97f65ee4c439aef75e6e13dbac24b5ed5463904a6b3696d",
            ),
            (
                "?project=web&graph=other&level=nodes&scope=folder:1",
                200,
                "cb16cda8f64cc63b3df284ea22f530d102fc9d155c86e6ea7c0023128ae0dfa1",
            ),
            (
                "?project=web&level=regions&scope=region:-1",
                200,
                "a7132cb6b8d5122d6d0977513e2faa5a021c3b1effc4de4e47a2830ed9717a1f",
            ),
            (
                "?project=web&level=regions&graph=missed",
                200,
                "1754485becc42642a97f65ee4c439aef75e6e13dbac24b5ed5463904a6b3696d",
            ),
            (
                "?project=web&scope=region:0",
                200,
                "47a525988dd2dc3f8acb8c2d44a0c3937acb3530426b840d448c2e5edbdb4d8e",
            ),
            (
                "?project=web&scope=region:1x&max_nodes=2",
                200,
                "ff9f1756e3c6c124fcf9395e5638d03c60add5b55aecc29f7029b533bc2b2447",
            ),
            (
                "?project=web&scope=region:&graph=missed",
                200,
                "1754485becc42642a97f65ee4c439aef75e6e13dbac24b5ed5463904a6b3696d",
            ),
            (
                "?project=lone",
                200,
                "1f29106e024469cc2d5b6ba69aa47fe85e54fd0298945b7e02cca6a76704f5c8",
            ),
            (
                "?project=lone&graph=missed",
                200,
                "1de4ecfcfdae52f7c0d13c66206c414c0251a01f77d521c471ceeeceaeb96b68",
            ),
            (
                "?project=api&graph=missed",
                200,
                "{\"nodes\":[],\"edges\":[],\"total_nodes\":0}",
            ),
        ];
        layout_seed(root, "web", true, true);
        layout_seed(root, "api", false, false);
        layout_seed(root, "lone", false, true);
        layout_seed(root, "raw", false, false);
        fs::write(db(root, "broken"), "not a database").unwrap();
        // SAFETY: This isolated child owns the region cache.
        unsafe { cbm_layout_regions_cache_clear() };
        for read_only in [false, true] {
            let s = Running::start(read_only, |_| {});
            for (query, code, expected) in cases {
                let mut client = s.connect();
                write!(client,"GET /api/layout{query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",s.port).unwrap();
                let mut bytes = Vec::new();
                client.read_to_end(&mut bytes).unwrap();
                let split =
                    bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                assert_eq!(
                    status(std::str::from_utf8(&bytes[..split]).unwrap()),
                    code
                );
                let payload = &bytes[split + 4..];
                if expected.starts_with('{') {
                    assert_eq!(payload, expected.as_bytes());
                } else {
                    assert_eq!(
                        format!("{:x}", Sha256::digest(payload)),
                        expected,
                        "{query}"
                    );
                }
            }
        }
        // SAFETY: Both servers have joined.
        unsafe { cbm_layout_regions_cache_clear() };
    })
}
fn xrepo(path: &str, code: i32) -> Value {
    let request = |standalone| {
        let r = Running::start(standalone, |_| {})
            .get(&format!("/api/xrepo/{path}"), code);
        assert!(r.starts_with(&format!("HTTP/1.1 {code} ")));
        assert!(r.contains("\r\nContent-Type: application/json\r\n"));
        body(&r).to_owned()
    };
    let reply = request(false);
    assert_eq!(reply, request(true));
    serde_json::from_str(&reply).unwrap()
}
fn seed(root: &Path, p: &str, kind: &str, props: &str) {
    let graph = Graph::new(root, p, "/tmp/xrepo");
    let a = graph.node(
        "Function",
        "fetchOrders",
        &format!("{p}.client.fetchOrders"),
        "src/client.ts",
        (12, 20),
        None,
    );
    let b = graph.node(
        "Route",
        "orders",
        &format!("{p}.__route__orders"),
        "",
        (0, 0),
        None,
    );
    if !kind.is_empty() {
        graph.edge(a, b, kind, Some(props));
    }
    if p == "bus" {
        graph.edge(a, b, "EMITS", None);
    }
}
#[test]
fn xrepo_summary_counts_caller_side_links_once() {
    isolated(|root| {
        seed(
            root,
            "web",
            "CROSS_GRAPHQL_CALLS",
            r#"{"target_project":"api","target_function":"orders","target_file":"graph/orders.go","operation":"Orders"}"#,
        );
        seed(
            root,
            "api",
            "CROSS_GRAPHQL_CALLS",
            r#"{"target_project":"web","target_function":"fetchOrders","callers":{"web:x":{"project":"web"}}}"#,
        );
        seed(
            root,
            "bus",
            "CROSS_CHANNEL",
            r#"{"target_project":"api","channel_name":"orders"}"#,
        );
        seed(root, "lone", "", "");
        rusqlite::Connection::open(db(root, "activity"))
            .unwrap()
            .execute_batch("CREATE TABLE agent_events (id INTEGER)")
            .unwrap();
        let summary = xrepo("summary", 200);
        assert_eq!(summary["total_links"], 2);
        let links = summary["links"].as_array().unwrap();
        assert_eq!(links.len(), 2);
        for (p, kind) in
            [("web", "CROSS_GRAPHQL_CALLS"), ("bus", "CROSS_CHANNEL")]
        {
            assert!(links.iter().any(|l| l["from"] == p
                && l["to"] == "api"
                && l["type"] == kind));
        }
        let repos = summary["repos"].as_array().unwrap();
        assert_eq!(repos.len(), 4);
        assert_eq!(summary["skipped"], json!([]));
        for repo in repos {
            assert_eq!(repo["indexed"], true);
            assert_eq!(repo["nodes"], 2);
        }
        let repo = |p: &str| repos.iter().find(|r| r["name"] == p).unwrap();
        assert_eq!(repo("api")["links_in"], 2);
        assert_eq!(repo("lone")["links_out"], 0);
        let r = xrepo(
            "links?from=web&to=api&type=CROSS_GRAPHQL_CALLS&limit=10&offset=0",
            200,
        );
        assert_eq!(r["total"], 1);
        let l = &r["links"][0];
        assert_eq!(l["via"], "Orders");
        assert_eq!(l["target_file"], "graph/orders.go");
        assert_eq!(l["source"]["file_path"], "src/client.ts");
        assert_eq!(l["source"]["line"], 12);
        assert_eq!(xrepo("links?from=api", 200)["total"], 0);
        for (path, code, error) in [
            ("links", 400, "missing from parameter"),
            ("links?from=../web", 400, "invalid from, to or type"),
            ("links?from=web&type=CALLS", 400, "invalid from, to or type"),
            ("links?from=web&to=%zz", 400, "invalid to or type"),
            ("links?from=missing", 404, "project not found"),
        ] {
            assert_eq!(xrepo(path, code)["error"], error);
        }
    })
}

#[repr(C)]
struct MatchResult {
    http: i32,
    asynchronous: i32,
    channel: i32,
    grpc: i32,
    graphql: i32,
    trpc: i32,
    scanned: i32,
    elapsed: f64,
    failed: bool,
    no_targets: bool,
    cancelled: bool,
    partial: bool,
    skipped: *mut c_void,
    count: i32,
}
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_cross_repo_match(
        source: *const c_char,
        targets: *const *const c_char,
        count: i32,
    ) -> MatchResult;
    fn cbm_cross_repo_result_free(result: *mut MatchResult);
}
fn run_pass(project: &str) {
    // SAFETY: The linked pass borrows the two strings and one target slot. Free its owned skip list.
    unsafe {
        let mut result = cbm_cross_repo_match(
            c(project).as_ptr(),
            [c"api".as_ptr()].as_ptr(),
            1,
        );
        let count = result.http + result.channel;
        cbm_cross_repo_result_free(&mut result);
        assert!(count > 0);
    }
}
fn web(root: &Path) {
    let dir = root.join("cache");
    let dir = dir.to_str().unwrap();
    let web = Graph::new(root, "web", dir);
    let api = Graph::new(root, "api", dir);
    for i in 0..3 {
        let name = format!("GET /orders/{i}");
        let caller = web.node(
            "Function",
            "fetchOrders",
            &format!("web.call{i}"),
            "src/client.ts",
            (10 + i, 0),
            None,
        );
        let local = web.node(
            "Route",
            name.as_str(),
            &format!("web.local-route{i}"),
            "src/client.ts",
            (0, 0),
            None,
        );
        web.edge(
            caller,
            local,
            "HTTP_CALLS",
            Some(&format!(r#"{{"url_path":"/orders/{i}","method":"GET"}}"#)),
        );
        let route = api.node(
            "Route",
            name,
            &format!("__route__GET__/orders/{i}"),
            "server.go",
            (0, 0),
            None,
        );
        let handler = api.node(
            "Function",
            "handleOrders",
            &format!("api.handle{i}"),
            "server.go",
            (0, 0),
            None,
        );
        api.edge(handler, route, "HANDLES", None);
    }
}
#[test]
fn xrepo_summary_skips_provider_and_listener_copies_from_the_pass() {
    isolated(|root| {
        web(root);
        for (p, name, kind) in [
            ("bus", "publishOrder", "EMITS"),
            ("api", "onOrder", "LISTENS_ON"),
        ] {
            let graph =
                Graph::new(root, p, root.join("cache").to_str().unwrap());
            let node = graph.node(
                "Function",
                name,
                &format!("{p}.{name}"),
                "bus.ts",
                (3, 0),
                None,
            );
            let channel = graph.node(
                "Channel",
                "orders",
                &format!("{p}.channel.orders"),
                "",
                (0, 0),
                Some(r#"{"transport":"kafka"}"#),
            );
            graph.edge(node, channel, kind, None);
        }
        run_pass("web");
        run_pass("bus");
        let api = rusqlite::Connection::open(db(root, "api")).unwrap();
        assert_eq!(
            api.query_row(
                "SELECT count(*) FROM edges WHERE type LIKE 'CROSS_%'",
                [],
                |row| row.get::<_, i32>(0)
            )
            .unwrap(),
            4
        );
        for _ in 0..2 {
            let r = xrepo("summary", 200);
            let arc = |from: &str, to: &str, kind: &str| {
                r["links"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|l| {
                        l["from"] == from && l["to"] == to && l["type"] == kind
                    })
                    .map(|l| l["count"].as_i64().unwrap())
            };
            for (p, kind, n) in
                [("web", "CROSS_HTTP_CALLS", 3), ("bus", "CROSS_CHANNEL", 1)]
            {
                assert_eq!(arc(p, "api", kind), Some(n));
                assert_eq!(arc("api", p, kind), None);
            }
            assert_eq!(r["total_links"], 4);
            api.execute_batch("UPDATE edges SET properties = json_remove(properties, '$.callers') WHERE type LIKE 'CROSS_%'").unwrap();
        }
    })
}
#[test]
fn xrepo_links_page_cap_and_not_found() {
    isolated(|root| {
        web(root);
        run_pass("web");
        let writer = rusqlite::Connection::open(db(root, "web")).unwrap();
        writer
            .execute_batch("BEGIN IMMEDIATE; DELETE FROM edges")
            .unwrap();
        let r = xrepo("links?from=web&to=api&limit=2&offset=2", 200);
        writer.execute_batch("ROLLBACK").unwrap();
        writer.close().unwrap();
        assert_eq!(r["total"], 3);
        assert_eq!(r["links"].as_array().unwrap().len(), 1);
        assert_eq!(r["links"][0]["source"]["line"], 12);
        let r = xrepo("links?from=web&limit=5000&offset=-4", 200);
        assert_eq!(r["limit"], 1000);
        assert_eq!(r["offset"], 0);
        fs::write(db(root, "web.adr"), "").unwrap();
        xrepo("links?from=web.adr", 404);
    })
}
#[test]
fn xrepo_summary_names_unreadable_project_databases() {
    isolated(|root| {
        seed(root, "web", "", "");
        fs::write(db(root, "broken"), "not a sqlite database ".repeat(256))
            .unwrap();
        let r = xrepo("summary", 200);
        assert_eq!(r["skipped"], json!(["broken"]));
        assert_eq!(r["repos"].as_array().unwrap().len(), 1);
        assert_eq!(r["truncated"], false);
        assert_eq!(
            xrepo("links?from=broken", 500)["error"],
            "cannot read links"
        );
        fs::rename(root.join("cache"), root.join("saved")).unwrap();
        assert_eq!(
            xrepo("summary", 500)["error"],
            "cannot read the project cache"
        );
    })
}
#[test]
fn xrepo_summary_caps_projects_after_sorting() {
    isolated(|root| {
        seed(root, "z-excluded", "", "");
        for i in 0..511 {
            fs::write(db(root, &format!("m{i:03}")), "").unwrap();
        }
        seed(root, "a-kept", "", "");
        let r = xrepo("summary", 200);
        assert_eq!(r["truncated"], true);
        assert_eq!(r["repos"].as_array().unwrap().len(), 1);
        assert_eq!(r["repos"][0]["name"], "a-kept");
    })
}
fn contains(r: &str, fields: &[&str]) {
    for field in fields {
        assert!(r.contains(field), "missing {field} in {r}");
    }
}
#[test]
fn ui_log_scopes_use_explicit_entry_ownership_and_survive_server_restart() {
    isolated(|_| {
        let data = r#"{"project":"fixture-a","page":"/?project=wrong","session":"project-scope-fixture","entries":[{"seq":1,"level":"error","message":"owned-a"},{"seq":2,"level":"error","project":"fixture-b","message":"owned-b"},{"seq":3,"level":"error","project":null,"message":"unknown-owner"}]}"#;
        Running::new().post("/api/ui-log", data, 200);
        let s = Running::new();
        let a =
            s.get("/api/logs?project=fixture-a&lines=1&min_level=error", 200);
        contains(&a, &["owned-a", "\"total\":1"]);
        assert!(!a.contains("owned-b") && !a.contains("unknown-owner"));
        assert!(
            s.get("/api/logs?project=fixture-b&lines=1", 200)
                .contains("owned-b")
        );
        let unknown = s.get("/api/logs?scope=unattributed&lines=10", 200);
        assert!(
            unknown.contains("unknown-owner")
                && !unknown.contains("owned-a")
                && !unknown.contains("owned-b")
        );
        s.get("/api/logs?project=", 400);
        s.get("/api/logs?project=fixture-a&scope=unattributed", 400);
    })
}
#[test]
fn ui_log_journal_is_canonical_for_info_retry_and_restart() {
    isolated(|root| {
        let data = r#"{"page":"/","session":"canonical-fixture","entries":[{"seq":1,"level":"info","source":"console","project":"fixture-a","message":"ordinary retained 10%_detail"}]}"#;
        let s = Running::new();
        assert!(s.post("/api/ui-log", data, 200).contains("\"accepted\":1"));
        contains(
            &s.post("/api/ui-log", data, 200),
            &["\"accepted\":0", "\"duplicates\":1"],
        );
        drop(s);
        let path = root.join("cache/logs/ui.log");
        assert_eq!(fs::read_to_string(&path).unwrap().matches('\n').count(), 1);
        fs::write(path, "unrelated export mutation\n").unwrap();
        let s = Running::new();
        let r = s.get("/api/ui-log", 200);
        contains(
            &r,
            &[
                "ordinary retained 10%_detail",
                "\"source\":\"sqlite\"",
                "activity.db",
                "\"total\":1",
            ],
        );
        assert!(!r.contains("unrelated export mutation"));
        contains(
            &s.get("/api/logs?project=fixture-a&min_level=info&q=10%25_", 200),
            &["ordinary retained 10%_detail", "\"total\":1"],
        );
        s.get("/api/logs?q=", 400);
        assert!(
            s.post("/api/ui-log", data, 200)
                .contains("\"duplicates\":1")
        );
    })
}
#[test]
fn ui_log_legacy_import_is_once_and_preserves_unknown_provenance_and_time() {
    isolated(|root| {
        let path = root.join("cache/logs");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("ui.log"),concat!(r#"{"received":"2026-01-01T00:00:00Z","page":"/?project=wrong","session":"","level":"info","source":"old-ui","project":"not-current","message":"legacy info fixture"}"#,"\n")).unwrap();
        contains(
            &Running::new().get("/api/ui-log", 200),
            &["legacy info fixture", "\"total\":1"],
        );
        let s = Running::new();
        assert!(s.get("/api/ui-log", 200).contains("\"total\":1"));
        contains(
            &s.get("/api/logs?scope=unattributed&q=legacy", 200),
            &["\"project\":null", "\"ts\":\"2026-01-01T00:00:00Z\""],
        );
        assert!(
            s.get("/api/logs?project=not-current&q=legacy", 200)
                .contains("\"total\":0")
        );
    })
}
#[test]
fn ui_agent_events_and_errors_use_daemon_port_and_survive_restart() {
    isolated(|_| {
        let data = r#"{"project":"demo","events":[{"ts":1000,"agent":"test fixture","run":"restart-fixture","seq":1,"phase":"end","tool":"Read"}]}"#;
        let s = Running::new();
        assert!(
            s.post("/api/agent-events", data, 200)
                .contains("\"accepted\":1")
        );
        // SAFETY: The log appender borrows a static string.
        unsafe {
            cbm_ui_log_append(c"level=error msg=index.failure.fixture path=test-fixture/broken.c".as_ptr())
        };
        drop(s);
        let s = Running::new();
        assert!(
            s.get("/api/agent-events?project=demo", 200)
                .contains("restart-fixture")
        );
        assert!(
            s.post("/api/agent-events", data, 200)
                .contains("\"duplicates\":1")
        );
        contains(
            &s.get("/api/logs?min_level=warn", 200),
            &["index.failure.fixture", "\"persistent\":true"],
        );
    })
}
#[test]
fn ui_log_post_writes_jsonl_and_tail_reads_it() {
    isolated(|root| {
        let s = Running::new();
        let data = r#"{"page":"/?project=demo","session":"s1","entries":[{"ts":"2026-09-08T10:00:00.000Z","seq":1,"level":"error","source":"rpc","message":"get_code_snippet returned no source","detail":"HTTP 200","stack":"Error: x\n    at y"},{"ts":"2026-09-08T10:00:01.000Z","seq":2,"level":"log","source":"console","message":"galaxy \"ready\""}]}"#;
        contains(
            &s.post("/api/ui-log", data, 200),
            &[
                "\"accepted\":2",
                "\"dropped\":0",
                "\"file_error\":false",
                "/logs/ui.log\"",
            ],
        );
        let content =
            fs::read_to_string(root.join("cache/logs/ui.log")).unwrap();
        assert_eq!(content.matches('\n').count(), 2);
        assert!(content.starts_with("{\"received\":\""));
        contains(
            &content,
            &[
                r#""page":"/?project=demo","session":"s1","seq":1"#,
                r#""level":"error","source":"rpc","message":"get_code_snippet returned no source","detail":"HTTP 200","stack":"Error: x\n    at y"}"#,
                r#""seq":2,"ts":"2026-09-08T10:00:01.000Z","level":"log","source":"console","message":"galaxy \"ready\""}"#,
            ],
        );
        let tail = s.get("/api/ui-log?lines=1", 200);
        contains(
            &tail,
            &[
                "\"partial\":true",
                "\"total\":2",
                "galaxy",
                "\"size_bytes\":",
            ],
        );
        assert!(
            !tail.contains("get_code_snippet")
                && !tail.contains("previous_path")
        );
        contains(
            &s.get("/api/ui-log?lines=10", 200),
            &["\"partial\":false", "get_code_snippet", "galaxy"],
        );
        contains(
            &s.get("/api/logs?lines=50", 200),
            &[
                "ui.error rpc: get_code_snippet returned no source",
                "ui.info console: galaxy",
            ],
        );
    })
}
#[test]
fn ui_log_post_refuses_bad_bodies() {
    isolated(|root| {
        let s = Running::new();
        let path = root.join("cache/logs/ui.log");
        for data in ["", "not json", r#"{"page":"/"}"#] {
            s.post("/api/ui-log", data, 400);
        }
        s.post(
            "/api/ui-log",
            &json!({"entries":[{"message":"a".repeat(70000)}]}).to_string(),
            413,
        );
        assert!(!path.exists());
        assert!(
            s.post("/api/ui-log", r#"{"entries":[42,{"message":"kept"}]}"#, 200)
                .contains("\"accepted\":1,\"dropped\":1")
        );
        assert!(path.exists());
    })
}
#[test]
fn ui_log_rotates_at_configured_size() {
    with_env(
        |cmd, _| {
            cmd.env("CBM_UI_LOG_ROTATE_BYTES", "300");
        },
        |root| {
            let s = Running::new();
            for name in ["first", "second", "third"] {
                s.post("/api/ui-log",&json!({"entries":[{"level":"info","message":format!("{name} {}","p".repeat(319))}]}).to_string(),200);
            }
            let current =
                fs::read_to_string(root.join("cache/logs/ui.log")).unwrap();
            let previous =
                fs::read_to_string(root.join("cache/logs/ui.log.1")).unwrap();
            assert!(
                current.contains("\"message\":\"third ")
                    && !current.contains("second")
            );
            assert!(
                previous.contains("\"message\":\"second ")
                    && !previous.contains("first")
            );
            contains(
                &s.get("/api/ui-log", 200),
                &["\"previous_path\":\"", "ui.log.1\"", "third "],
            );
        },
    )
}
