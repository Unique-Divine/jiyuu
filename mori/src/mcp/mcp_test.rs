//! Shared linked fixtures for the MCP tool tests.
use crate::{store_adr_ffi::Adr, store_api, store_rows::Node};
use rusqlite::ffi;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs,
    path::Path,
    ptr::{null, null_mut},
    sync::{Mutex, MutexGuard},
};

type Handle = *mut c_void;
type Text = *const c_char;
type Begin = unsafe extern "C" fn(Handle, Text) -> bool;
type End = unsafe extern "C" fn(Handle, Text);

// The linked services also declare these handles with their opaque types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_server_new(path: Text) -> Handle;
    fn cbm_mcp_server_free(s: Handle);
    fn cbm_mcp_server_store(s: Handle) -> Handle;
    fn cbm_mcp_server_set_project(s: Handle, p: Text);
    fn cbm_mcp_handle_tool(s: Handle, tool: Text, args: Text) -> *mut c_char;
    fn cbm_mcp_server_set_project_mutation_guard(
        s: Handle,
        begin: Option<Begin>,
        end: Option<End>,
        ctx: Handle,
    );
    fn cbm_mcp_server_set_project_mutation_try_guard(
        s: Handle,
        begin: Option<Begin>,
    );
    fn cbm_mcp_server_cancel_active(s: Handle) -> bool;
    fn cbm_mcp_server_request_scope_begin(s: Handle) -> bool;
    fn cbm_mcp_server_request_scope_end(s: Handle);
    fn cbm_store_upsert_project(store: Handle, name: Text, root: Text) -> i32;
    fn cbm_store_upsert_node(store: Handle, node: *const Node) -> i64;
    fn cbm_store_observed_lookup(
        store: Handle,
        project: Text,
        from: Text,
        to: Text,
        count: *mut i64,
        label: *mut c_char,
        cap: usize,
        last: *mut c_char,
        n: usize,
    ) -> i32;
    fn cbm_index_supervisor_spawn_count() -> i32;
    fn cbm_project_name_from_path(root: Text) -> *mut c_char;
}

fn c(text: &str) -> CString {
    CString::new(text).unwrap()
}
fn path(p: &Path) -> CString {
    c(p.to_str().unwrap())
}
unsafe fn take(raw: *mut c_char) -> String {
    assert!(!raw.is_null());
    // SAFETY: the caller transfers one owned, terminated native allocation.
    unsafe {
        let bytes = CStr::from_ptr(raw).to_bytes().to_owned();
        libc::free(raw.cast());
        String::from_utf8(bytes).unwrap()
    }
}

fn isolated(run: impl FnOnce(&Path)) {
    isolated_with_env(&[], run);
}

fn isolated_with_env(env: &[(&str, &str)], run: impl FnOnce(&Path)) {
    if let Some(dir) = std::env::var_os("MORI_TOOL_TEST_DIR") {
        run(dir.as_ref());
        return;
    }
    let cache = TempDir::new();
    let home = TempDir::new();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home.0)
        .env("CBM_CACHE_DIR", &cache.0)
        .env("MORI_TOOL_TEST_DIR", &cache.0)
        .envs(env.iter().copied())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ]);
    assert!(child.status().unwrap().success());
}

struct Db(Handle);
impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: each opened path has exactly one owner.
        unsafe {
            store_api::close(self.0);
        }
    }
}
impl Db {
    fn open(file: &Path) -> Self {
        // SAFETY: the store copies the terminated path before returning.
        let db = unsafe { store_api::open_path(path(file).as_ptr()) };
        assert!(!db.is_null());
        Self(db)
    }
    fn seed(cache: &Path, project: &str, root: &Path) -> Self {
        let db = Self::open(&cache.join(format!("{project}.db")));
        upsert(db.0, project, root);
        db
    }
}
fn upsert(store: Handle, project: &str, root: &Path) {
    // SAFETY: the fixture owns the store and lends both strings through upsert.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(
                store,
                c(project).as_ptr(),
                path(root).as_ptr(),
            )
        },
        0
    );
}
fn write_adr(store: Handle, project: &str, text: &str) {
    // SAFETY: the fixture retains the store and both strings for this call.
    assert_eq!(
        unsafe {
            store_api::adr_store(store, c(project).as_ptr(), c(text).as_ptr())
        },
        0
    );
}
fn read_adr(store: Handle, project: &str) -> Option<String> {
    let mut out = Adr::default();
    // SAFETY: get fills the row and free releases it after copying content.
    unsafe {
        let status = store_api::adr_get(store, c(project).as_ptr(), &mut out);
        let content = match status {
            0 => {
                Some(CStr::from_ptr(out.fields[1]).to_str().unwrap().to_owned())
            }
            -2 => None,
            _ => panic!("ADR read failed {status}"),
        };
        store_api::adr_free(&mut out);
        content
    }
}
#[derive(Default)]
struct Probe {
    observe: Option<std::path::PathBuf>,
    present: Vec<bool>,
    replacement: Option<(std::path::PathBuf, std::path::PathBuf)>,
    replaced: Option<bool>,
    steps: Vec<String>,
    fail_at: usize,
    begin: Vec<String>,
    tries: Vec<String>,
    end: Vec<String>,
    deny: usize,
    deny_try: usize,
    cancel: usize,
    cancelled: Option<bool>,
    server: usize,
}
unsafe fn record(ctx: Handle, project: Text, kind: Event) -> bool {
    // SAFETY: the server retains this fixture's boxed probe through every callback.
    let mut p = unsafe { &*ctx.cast::<Mutex<Probe>>() }.lock().unwrap();
    // SAFETY: the callback lends a nullable, terminated name for this call.
    let name = if project.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(project) }
            .to_string_lossy()
            .into_owned()
    };
    if let Some(file) = &p.observe {
        let exists = file.exists();
        p.present.push(exists);
    }
    match kind {
        Event::Begin => {
            p.begin.push(name);
            if let Some((replacement, live)) = p.replacement.take() {
                // SAFETY: the callback exclusively owns both private database paths.
                let removed = unsafe {
                    corrupt_test::cbm_remove_db_sidecars(path(&live).as_ptr())
                } == 0;
                p.replaced =
                    Some(removed && fs::rename(replacement, live).is_ok());
            }
            if p.cancel == p.begin.len() {
                // SAFETY: the guard callback runs inside a request on this live server.
                p.cancelled = Some(unsafe {
                    cbm_mcp_server_cancel_active(p.server as Handle)
                });
            }
            p.deny != p.begin.len()
        }
        Event::Try => {
            p.tries.push(name);
            p.deny_try != p.tries.len()
        }
        Event::End => {
            p.end.push(name);
            true
        }
    }
}
enum Event {
    Begin,
    Try,
    End,
}
unsafe extern "C" fn begin(ctx: Handle, project: Text) -> bool {
    // SAFETY: the server supplies the registered probe and borrowed project.
    unsafe { record(ctx, project, Event::Begin) }
}
unsafe extern "C" fn try_begin(ctx: Handle, project: Text) -> bool {
    // SAFETY: the server supplies the registered probe and borrowed project.
    unsafe { record(ctx, project, Event::Try) }
}
unsafe extern "C" fn end(ctx: Handle, project: Text) {
    // SAFETY: the server supplies the registered probe and borrowed project.
    unsafe {
        record(ctx, project, Event::End);
    }
}
struct Server(Handle, Box<Mutex<Probe>>);
impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the probe outlives the owned server.
        unsafe {
            cbm_mcp_server_free(self.0);
        }
    }
}
impl Server {
    fn new() -> Self {
        // SAFETY: null selects the embedded server.
        let server = unsafe { cbm_mcp_server_new(null()) };
        assert!(!server.is_null());
        Self(
            server,
            Box::new(Mutex::new(Probe {
                server: server as usize,
                ..Probe::default()
            })),
        )
    }
    fn store(&self) -> Handle {
        // SAFETY: the server owns the returned store.
        let store = unsafe { cbm_mcp_server_store(self.0) };
        assert!(!store.is_null());
        store
    }
    fn embedded(project: &str, root: &Path) -> Self {
        let server = Self::new();
        upsert(server.store(), project, root);
        // SAFETY: the server copies the project name.
        unsafe {
            cbm_mcp_server_set_project(server.0, c(project).as_ptr());
        }
        server
    }
    fn guard(&self, nonblocking: bool) {
        // SAFETY: the boxed mutex stays at a stable address until server shutdown.
        unsafe {
            cbm_mcp_server_set_project_mutation_guard(
                self.0,
                Some(begin),
                Some(end),
                std::ptr::from_ref(&*self.1).cast_mut().cast(),
            );
            if nonblocking {
                cbm_mcp_server_set_project_mutation_try_guard(
                    self.0,
                    Some(try_begin),
                );
            }
        }
    }
    fn probe(&self) -> MutexGuard<'_, Probe> {
        self.1.lock().unwrap()
    }
    fn events(&self, begin: &[&str], end: &[&str]) {
        let p = self.probe();
        assert_eq!(p.begin, begin);
        assert_eq!(p.end, end);
    }
    fn call(&self, tool: &str, args: Value) -> String {
        // SAFETY: both strings live through dispatch, which returns an owned reply.
        unsafe {
            take(cbm_mcp_handle_tool(
                self.0,
                c(tool).as_ptr(),
                c(&args.to_string()).as_ptr(),
            ))
        }
    }
}
fn success(reply: &str) {
    assert!(!reply.contains(r#""isError":true"#), "{reply}");
}
fn error(reply: &str, reason: &str) {
    assert!(
        reply.contains(r#""isError":true"#) && reply.contains(reason),
        "{reply}"
    );
}
fn inner(reply: &str) -> Value {
    let envelope: Value = serde_json::from_str(reply).unwrap();
    serde_json::from_str(envelope["content"][0]["text"].as_str().unwrap())
        .unwrap()
}
#[path = "mutation_test.rs"]
mod mutation_test;

#[path = "cross_test.rs"]
mod cross_test;

#[path = "corrupt_test.rs"]
mod corrupt_test;

#[path = "rpc_test.rs"]
mod rpc_test;

#[path = "discovery_test.rs"]
mod discovery_test;

#[path = "argument_test.rs"]
mod argument_test;

#[path = "server_test.rs"]
mod server_test;
fn check(raw: &str, expected: &[&str], excluded: &[&str]) {
    for piece in expected {
        assert!(raw.contains(piece), "missing {piece} in {raw}");
    }
    for piece in excluded {
        assert!(!raw.contains(piece), "unexpected {piece} in {raw}");
    }
}
impl Server {
    fn node(
        &self,
        project: &str,
        label: &str,
        name: &str,
        qn: &str,
        file: &str,
        lines: std::ops::RangeInclusive<i32>,
    ) -> i64 {
        let [project, label, name, qn, file] =
            [project, label, name, qn, file].map(c);
        let node = Node {
            project: project.as_ptr(),
            label: label.as_ptr(),
            name: name.as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: file.as_ptr(),
            start_line: *lines.start(),
            end_line: *lines.end(),
            ..Node::default()
        };
        // SAFETY: all strings stay live until the store copies the row.
        let id = unsafe { cbm_store_upsert_node(self.store(), &node) };
        assert!(id > 0);
        id
    }
}
#[path = "outline_test.rs"]
mod outline_test;

impl Server {
    fn edge(&self, project: &str, source: i64, target: i64, kind: &str) -> i64 {
        self.insert_edge(project, source, target, kind, None)
    }
    fn insert_edge(
        &self,
        project: &str,
        source: i64,
        target: i64,
        kind: &str,
        props: Option<&str>,
    ) -> i64 {
        let props = props.map(c);
        use crate::store_rows::Edge;
        unsafe extern "C" {
            fn cbm_store_insert_edge(store: Handle, edge: *const Edge) -> i64;
        }
        let [project, kind] = [project, kind].map(c);
        let edge = Edge {
            id: 0,
            project: project.as_ptr(),
            source,
            target,
            kind: kind.as_ptr(),
            props: props.as_ref().map_or(null(), |p| p.as_ptr()),
        };
        // SAFETY: the store copies both strings before returning the edge ID.
        let id = unsafe { cbm_store_insert_edge(self.store(), &edge) };
        assert!(id > 0);
        id
    }
}
fn content(reply: &str) -> String {
    let envelope: Value = serde_json::from_str(reply).unwrap();
    envelope.get("result").unwrap_or(&envelope)["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}
#[path = "search_test.rs"]
mod search_test;

fn grouped_row<'a>(leg: &'a Value, name: &str) -> (&'a Value, &'a Value) {
    for group in leg["groups"].as_array().unwrap() {
        for row in group["rows"].as_array().unwrap() {
            if row[0] == name {
                return (&group["qn_prefix"], row);
            }
        }
    }
    panic!("missing {name} in {leg}");
}

fn snippet(run: impl FnOnce(&Server, &Path)) {
    isolated(|cache| {
        let root = cache.join("project");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("main.go"),"package main\n\nfunc HandleRequest() error {\n\treturn nil\n}\n\nfunc ProcessOrder(id int) {\n\t// process\n}\n\nfunc Run() {\n\t// server\n}\n").unwrap();
        let project = "test-project";
        let s = Server::embedded(project, &root);
        let function = |name: &str, qn: &str, start: i32, properties: &CStr| {
            let name = c(name);
            let qn = c(qn);
            // SAFETY: all strings live through insertion into the embedded store.
            let id = unsafe {
                cbm_store_upsert_node(
                    s.store(),
                    &Node {
                        project: c"test-project".as_ptr(),
                        label: c"Function".as_ptr(),
                        name: name.as_ptr(),
                        qualified_name: qn.as_ptr(),
                        file_path: c"main.go".as_ptr(),
                        start_line: start,
                        end_line: start + 2,
                        properties: properties.as_ptr(),
                        ..Node::default()
                    },
                )
            };
            assert!(id > 0);
            id
        };
        let handler=function("HandleRequest","test-project.cmd.server.main.HandleRequest",3,cr#"{"signature":"func HandleRequest() error","return_type":"error","is_exported":true,"base_classes":["HandlerBase","Audited"]}"#);
        let order = function(
            "ProcessOrder",
            "test-project.cmd.server.main.ProcessOrder",
            7,
            cr#"{"signature":"func ProcessOrder(id int)"}"#,
        );
        let server = s.node(
            project,
            "Function",
            "Run",
            "test-project.cmd.server.Run",
            "main.go",
            11..=13,
        );
        s.node(
            project,
            "Function",
            "Run",
            "test-project.cmd.worker.Run",
            "main.go",
            11..=13,
        );
        s.edge(project, handler, order, "CALLS");
        s.edge(project, handler, server, "CALLS");
        run(&s, &root);
    });
}

#[path = "trace_test.rs"]
mod trace_test;

#[path = "recursion_test.rs"]
mod recursion_test;

#[path = "override_test.rs"]
mod override_test;

#[path = "paging_test.rs"]
mod paging_test;

#[path = "evidence_test.rs"]
mod evidence_test;

#[path = "bm25_test.rs"]
mod bm25_test;

#[path = "semantic_test.rs"]
mod semantic_test;

#[path = "snippet_test.rs"]
mod snippet_test;

#[path = "coverage_test.rs"]
mod coverage_test;

#[path = "query_test.rs"]
mod query_test;

#[path = "architecture_test.rs"]
mod architecture_test;

#[cfg(unix)]
#[path = "adr_test.rs"]
mod adr_test;

fn indexing(env: &[(&str, &str)], run: impl FnOnce(&Path)) {
    isolated_with_env(env, |cache| {
        unsafe extern "C" {
            fn cbm_alloc_init();
        }
        // SAFETY: this isolated process has not yet opened a store or started the pipeline.
        unsafe { cbm_alloc_init() };
        run(cache);
    });
}

#[path = "status_test.rs"]
mod status_test;

#[path = "output_test.rs"]
mod output_test;

#[path = "projects_test.rs"]
mod projects_test;

#[path = "storage_test.rs"]
mod storage_test;

#[cfg(unix)]
#[path = "catalog_test.rs"]
mod catalog_test;

#[path = "code_args_test.rs"]
mod code_args_test;

#[cfg(unix)]
#[path = "code_scope_test.rs"]
mod code_scope_test;

#[path = "code_pages_test.rs"]
mod code_pages_test;

#[path = "code_raw_test.rs"]
mod code_raw_test;

#[path = "code_text_test.rs"]
mod code_text_test;

#[cfg(unix)]
use crate::daemon_test::TempDir;

#[cfg(windows)]
pub(crate) struct TempDir(pub(crate) std::path::PathBuf);

#[cfg(windows)]
impl TempDir {
    pub(crate) fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "mori-mcp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    continue;
                }
                Err(e) => panic!("{}: {e}", dir.display()),
            }
        }
    }
}

#[cfg(windows)]
impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[path = "code_filter_test.rs"]
mod code_filter_test;

#[path = "code_scan_test.rs"]
mod code_scan_test;

#[path = "code_files_test.rs"]
mod code_files_test;

#[path = "changes_base_test.rs"]
mod changes_base_test;

#[path = "changes_paths_test.rs"]
mod changes_paths_test;

#[path = "changes_pages_test.rs"]
mod changes_pages_test;

#[path = "changes_seed_test.rs"]
mod changes_seed_test;

#[path = "changes_config_test.rs"]
mod changes_config_test;

#[path = "changes_walk_test.rs"]
mod changes_walk_test;

#[path = "compare_test.rs"]
mod compare_test;

#[path = "index_tools_test.rs"]
mod index_tools_test;

#[path = "index_results_test.rs"]
mod index_results_test;

#[path = "index_host_test.rs"]
mod index_host_test;

#[cfg(unix)]
pub(crate) fn run_worker(args: Text, response: &Path) {
    index_recovery_test::install_fault();
    // The production worker exits immediately after writing the response.
    let server = std::mem::ManuallyDrop::new(Server::new());
    // SAFETY: the worker invocation keeps its arguments live until process exit.
    let result = unsafe {
        take(cbm_mcp_handle_tool(
            server.0,
            c"index_repository".as_ptr(),
            args,
        ))
    };
    fs::write(response, result).unwrap();
}

#[cfg(unix)]
#[path = "index_limits_test.rs"]
mod index_limits_test;

#[path = "index_share_test.rs"]
mod index_share_test;

#[path = "update_during_queries_test.rs"]
mod update_during_queries_test;

#[path = "index_recovery_test.rs"]
mod index_recovery_test;

#[path = "index_policy_test.rs"]
mod index_policy_test;

#[path = "index_roots_test.rs"]
mod index_roots_test;
