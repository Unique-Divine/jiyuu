//! The graph UI's HTTP server: request checks, routes and lifecycle. It
//! listens on 127.0.0.1 only.
//!
//! The daemon runs it beside its watcher, and `mori ui` runs a read-only one.
//! `http_transport.rs` owns the sockets and calls `cbm_http_server_dispatch`
//! on the one thread inside `cbm_http_server_run`. Each server has its own MCP
//! server for `/rpc`.

#[path = "executable_path.rs"]
mod executable_path;
#[path = "server_handlers.rs"]
mod handlers;
#[path = "index_jobs.rs"]
mod index_jobs;
#[path = "server_log.rs"]
mod log;
#[path = "processes.rs"]
mod processes;
#[path = "request_json.rs"]
mod request_json;
#[path = "routes.rs"]
mod routes;

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use index_jobs::{Executor, IndexExecutor, Jobs};
use request_json::Json;
use routes::Route;

use crate::ffi_output::c_str;
use crate::ui_atlas_impact::{
    cbm_atlas_impact_analysis_cancel, cbm_atlas_impact_analysis_shutdown,
};
use crate::ui_config::cache_or_temp_dir;
use crate::ui_handler::{Answer, HttpError, Query, Responder, error_answer};
use crate::ui_http_transport::{NativeRequest, Reply, Transport};
use crate::{
    ui_atlas_graph, ui_layout_handler, ui_logs, ui_source_routes, ui_xrepo,
};

const RPC_BODY_MAX: usize = 1024 * 1024;
const INDEX_BODY_MAX: usize = 4096;
const ROOT_CAP: usize = 4096;
const ERROR_CAP: usize = 1024;

const JSON: &str = "Content-Type: application/json\r\n";
const HTML: &str = "Content-Type: text/html; charset=utf-8\r\n";
const NO_STORE: &str = "Cache-Control: no-store\r\n";
const NOSNIFF: &str = "X-Content-Type-Options: nosniff\r\n";
/// The page may talk to this server, to an optional inference server on this
/// machine, and to the pinned browser model on Hugging Face with its download
/// host. The rest covers the bundled app: inline styles, three.js textures,
/// Monaco workers and WASM.
const CSP: &str = "Content-Security-Policy: default-src 'self'; \
    connect-src 'self' http://127.0.0.1:4141 \
    https://huggingface.co https://us.aws.cdn.hf.co; \
    img-src 'self' data: blob:; script-src 'self' 'wasm-unsafe-eval'; \
    style-src 'self' 'unsafe-inline'; font-src 'self' data:; \
    worker-src 'self' blob:; object-src 'none'; base-uri 'none'; \
    frame-ancestors 'none'\r\n";

type MutationBegin = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;
type MutationEnd = unsafe extern "C" fn(*mut c_void, *const c_char);
type McpIndexExecutor = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    bool,
) -> *mut c_char;

/// `cbm_embedded_file_t`
#[repr(C)]
struct EmbeddedFile {
    path: *const c_char,
    data: *const u8,
    size: c_uint,
    content_type: *const c_char,
}

// Other modules have their own types for the MCP server and its callbacks.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_embedded_lookup(path: *const c_char) -> *const EmbeddedFile;
    fn cbm_cli_get_version() -> *const c_char;
    fn cbm_hmac_sha256(
        key: *const c_void,
        key_len: usize,
        data: *const c_void,
        data_len: usize,
        out: *mut u8,
    );
    fn cbm_secure_zero(buffer: *mut c_void, length: usize);
    fn cbm_is_dir(path: *const c_char) -> bool;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_workspace_home_dir() -> *const c_char;
    fn cbm_workspace_cache_dir() -> *const c_char;
    fn cbm_workspace_root_allowed(
        root: *const c_char,
        home: *const c_char,
        cache: *const c_char,
        allowed: *const c_char,
        error: *mut c_char,
        error_size: usize,
    ) -> bool;
    fn cbm_log_http_request(
        component: *const c_char,
        method: *const c_char,
        path: *const c_char,
        status: c_int,
        duration_ms: i64,
        request_bytes: usize,
        response_bytes: usize,
    );
    fn cbm_mem_class_flush_thread();
    #[cfg(unix)]
    fn cbm_git_context_set_capture_cancel(
        cancelled: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
        context: *mut c_void,
    );

    fn cbm_mcp_server_new(store: *const c_char) -> *mut c_void;
    fn cbm_mcp_server_free(server: *mut c_void);
    fn cbm_mcp_server_set_background_tasks(server: *mut c_void, enabled: bool);
    fn cbm_mcp_server_set_index_executor(
        server: *mut c_void,
        executor: McpIndexExecutor,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_project_mutation_guard(
        server: *mut c_void,
        begin: Option<MutationBegin>,
        end: Option<MutationEnd>,
        context: *mut c_void,
    );
    fn cbm_mcp_server_set_project_mutation_try_guard(
        server: *mut c_void,
        try_begin: Option<MutationBegin>,
    );
    fn cbm_mcp_server_request_scope_begin(server: *mut c_void) -> bool;
    fn cbm_mcp_server_request_scope_end(server: *mut c_void);
    fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
    fn cbm_mcp_server_handle(
        server: *mut c_void,
        request: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_text_result(text: *const c_char, is_error: bool) -> *mut c_char;
}

/// The daemon's per-project gate for changes.
#[derive(Clone, Copy)]
struct Guard {
    begin: MutationBegin,
    end: MutationEnd,
    context: *mut c_void,
}

/// A mutation in progress. Dropping it ends the mutation, on every path.
struct Held<'a>(Option<(Guard, &'a CStr)>);

struct Busy;

impl Guard {
    /// Begin a mutation of `project`. A server without a guard always may.
    fn hold(guard: Option<Self>, project: &CStr) -> Result<Held<'_>, Busy> {
        if let Some(Self { begin, context, .. }) = guard
            // SAFETY: the daemon keeps the callbacks and their context until
            // the server is freed.
            && !unsafe { begin(context, c_str(project)) }
        {
            return Err(Busy);
        }
        Ok(Held(guard.map(|guard| (guard, project))))
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Some((Guard { end, context, .. }, project)) = self.0 {
            // SAFETY: as in hold, which began this mutation.
            unsafe { end(context, c_str(project)) };
        }
    }
}

/// What the daemon sets before it starts the loop.
struct Hooks {
    watcher: *mut c_void,
    executor: Option<Executor>,
    guard: Option<Guard>,
    secret: Option<[u8; 32]>,
}

const IDLE: u8 = 0;
const SCHEDULED: u8 = 1;
const RUNNING: u8 = 2;
const COMPLETED: u8 = 3;

pub(crate) struct Server {
    transport: Transport,
    mcp: *mut c_void,
    hooks: Mutex<Hooks>,
    jobs: Mutex<Jobs>,
    stopped: AtomicBool,
    run_state: AtomicU8,
    read_only: bool,
}

/// A panic is answered or contained where it happens, so a lock it left is
/// still good to use.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a request's one reply goes.
struct Out {
    reply: Reply,
    context: *mut c_void,
    /// The CORS headers, once the origin is accepted.
    cors: String,
}

impl Out {
    fn responder(&self, headers: &str, run: impl FnOnce(&Responder)) {
        let headers = CString::new(headers).unwrap_or_default();
        // SAFETY: the transport's reply context is live through dispatch, and
        // the headers outlive the responder.
        run(&unsafe {
            Responder::new(self.reply, self.context, headers.as_ptr(), 0)
        });
    }

    fn send(&self, status: c_int, headers: &str, body: &[u8]) {
        self.responder(headers, |responder| responder.send(status, body));
    }

    fn json(&self, (status, body): Answer) {
        self.send(status, &format!("{}{JSON}", self.cors), &body);
    }

    /// Let a route with its own error reply answer in JSON.
    fn json_responder(&self, run: impl FnOnce(&Responder)) {
        self.responder(&format!("{}{JSON}", self.cors), run);
    }
}

fn is_json(content_type: &[u8]) -> bool {
    const TYPE: &[u8] = b"application/json";
    content_type
        .split_at_checked(TYPE.len())
        .is_some_and(|(kind, rest)| {
            let mut rest =
                rest.iter().skip_while(|byte| matches!(byte, b' ' | b'\t'));
            kind.eq_ignore_ascii_case(TYPE)
                && matches!(rest.next(), None | Some(b';'))
        })
}

fn hex_digest(text: &[u8]) -> Option<[u8; 32]> {
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut out = [0; 32];
    let (pairs, rest) = text.as_chunks::<2>();
    if pairs.len() != out.len() || !rest.is_empty() {
        return None;
    }
    for (byte, &[high, low]) in out.iter_mut().zip(pairs) {
        *byte = digit(high)? << 4 | digit(low)?;
    }
    Some(out)
}

/// The embedded file at `path`: its bytes and content type.
fn embedded(path: &[u8]) -> Option<(&'static [u8], String)> {
    let path = CString::new(path).ok()?;
    // SAFETY: the table and the files it names are part of the program.
    unsafe {
        let file = cbm_embedded_lookup(c_str(&path)).as_ref()?;
        let size = file.size as usize;
        let data = if size == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(file.data, size)
        };
        let kind = CStr::from_ptr(file.content_type).to_string_lossy();
        Some((data, kind.into_owned()))
    }
}

impl Server {
    fn port(&self) -> c_int {
        self.transport.port()
    }

    /// Check who is asking, and set the CORS headers. False when the request
    /// was refused and answered.
    fn admit(&self, request: &NativeRequest, out: &mut Out) -> bool {
        let port = self.port();
        let refuse = |out: &Out, status, message| {
            out.send(status, "", &error_answer(status, message).1);
            false
        };
        let (host, origin) = (request.host(), request.origin());
        if request.http_minor() == 1 && host.is_empty() {
            return refuse(out, 400, "Host header required");
        }
        // Any other name means a DNS name rebound to this machine, or a proxy
        // in front of the port.
        let is_ip = host == format!("127.0.0.1:{port}").as_bytes();
        let is_name = host == format!("localhost:{port}").as_bytes();
        if !host.is_empty() && !is_ip && !is_name {
            return refuse(out, 403, "forbidden host");
        }
        // The origin has to be this server under the name in Host. Another
        // port on localhost is somebody else.
        let expected = if is_name {
            format!("http://localhost:{port}")
        } else {
            format!("http://127.0.0.1:{port}")
        };
        if !origin.is_empty()
            && (host.is_empty() || origin != expected.as_bytes())
        {
            return refuse(out, 403, "forbidden origin");
        }
        if !origin.is_empty() {
            out.cors = format!("Access-Control-Allow-Origin: {expected}\r\n");
        }
        out.cors.push_str(if self.read_only {
            "Access-Control-Allow-Methods: POST, GET, OPTIONS\r\n"
        } else {
            "Access-Control-Allow-Methods: POST, GET, DELETE, OPTIONS\r\n"
        });
        out.cors
            .push_str("Access-Control-Allow-Headers: Content-Type\r\n");
        // A form on another site can post, but not as JSON.
        let path = request.path();
        let protected =
            matches!(path, b"/api" | b"/rpc") || path.starts_with(b"/api/");
        if protected && request.is_post() && !is_json(request.content_type()) {
            out.json(error_answer(415, "application/json required"));
            return false;
        }
        true
    }

    fn dispatch(&self, request: &NativeRequest, out: &mut Out) {
        if self.stopped.load(Ordering::SeqCst) || !self.admit(request, out) {
            return;
        }
        let query = Query(request.query());
        let body = request.body();
        let (watcher, guard) = {
            let hooks = lock(&self.hooks);
            (hooks.watcher, hooks.guard)
        };
        let cors = &out.cors;
        match routes::select(request.method(), request.path(), self.read_only) {
            Route::Preflight => out.send(204, cors, b""),
            Route::Home => match embedded(b"/index.html") {
                Some((data, _)) => {
                    let headers = format!(
                        "{cors}{HTML}Cache-Control: no-cache\r\n{NOSNIFF}{CSP}"
                    );
                    out.send(200, &headers, data);
                }
                None => out.send(404, cors, b"no frontend embedded"),
            },
            Route::Asset => match embedded(request.path()) {
                Some((data, kind)) => {
                    let headers = format!(
                        "{cors}Content-Type: {kind}\r\nCache-Control: public, \
                         max-age=31536000, immutable\r\n{NOSNIFF}{CSP}"
                    );
                    out.send(200, &headers, data);
                }
                None => out.send(404, cors, b"not found"),
            },
            Route::NotFound => out.send(404, cors, b"not found"),
            Route::RuntimeConfig => {
                let (status, body) =
                    ui_logs::runtime_config(self.port(), request);
                out.send(status, ui_logs::SETTINGS_HEADERS, &body);
            }
            Route::Readiness => self.readiness(request.query(), out),
            Route::Rpc => self.rpc(request, out),
            Route::Layout => out.json_responder(|responder| {
                ui_layout_handler::serve(responder, &cache_or_temp_dir(), query);
            }),
            Route::XrepoSummary => out.json_responder(|responder| {
                ui_xrepo::serve(responder, &cache_or_temp_dir(), None);
            }),
            Route::XrepoLinks => out.json_responder(|responder| {
                ui_xrepo::serve(responder, &cache_or_temp_dir(), Some(query));
            }),
            Route::Atlas(name) => {
                let (cache, query, headers) = (
                    cache_or_temp_dir(),
                    CString::new(query.0).unwrap_or_default(),
                    CString::new(format!("{cors}{JSON}")).unwrap_or_default(),
                );
                // SAFETY: every string and the reply context outlive the call.
                unsafe {
                    ui_atlas_graph::http::mori_ui_atlas_reply(
                        name.as_ptr(),
                        cache.as_ptr(),
                        query.as_ptr(),
                        out.reply,
                        out.context,
                        headers.as_ptr(),
                        0,
                    );
                }
            }
            Route::Source(route) => {
                let cache = cache_or_temp_dir();
                match ui_source_routes::serve(route, &cache, query) {
                    Ok(page) if route.is_page() => {
                        out.send(200, &format!("{cors}{HTML}"), &page);
                    }
                    Ok(body) => out.json((200, body)),
                    Err(HttpError(status, message)) => {
                        out.json(error_answer(status, message));
                    }
                }
            }
            Route::RepoInfo => out.json(handlers::repo_info(query)),
            Route::Index => out.json(self.start_index(body)),
            Route::IndexStatus => {
                out.json((200, lock(&self.jobs).status_json()));
            }
            Route::UiConfig => {
                // SAFETY: the version is a C string that stays.
                let version = unsafe { CStr::from_ptr(cbm_cli_get_version()) };
                let language = request.accept_language();
                let version = version.to_string_lossy();
                out.json(ui_logs::ui_config(language, &version));
            }
            Route::DeleteProject => {
                out.json(handlers::delete_project(guard, watcher, query));
            }
            Route::Browse => out.json(handlers::browse(query)),
            Route::AdrGet => out.json(handlers::adr(query)),
            Route::AdrSave => out.json(handlers::save_adr(guard, body)),
            Route::ProjectHealth => {
                out.json(handlers::project_health(watcher, query));
            }
            Route::Processes => out.json((200, processes::json())),
            Route::AgentEvents => out.json(ui_logs::agent_events(request)),
            Route::Logs => out.json(ui_logs::get_logs(query)),
            Route::UiLog => out.json(ui_logs::ui_log(request)),
        }
    }

    /// `GET /__cbm/ui-readiness`: prove that this server belongs to the
    /// daemon that knows the secret, without showing the secret.
    fn readiness(&self, query: &[u8], out: &Out) {
        let hooks = lock(&self.hooks);
        let Some(secret) = &hooks.secret else {
            out.send(503, NO_STORE, b"readiness proof unavailable");
            return;
        };
        let challenge = query.strip_prefix(b"challenge=").and_then(hex_digest);
        let Some(challenge) = challenge else {
            out.send(400, NO_STORE, b"invalid challenge");
            return;
        };
        let mut proof = [0u8; 32];
        // SAFETY: each pointer covers the 32 bytes given with it.
        unsafe {
            cbm_hmac_sha256(
                secret.as_ptr().cast(),
                secret.len(),
                challenge.as_ptr().cast(),
                challenge.len(),
                proof.as_mut_ptr(),
            );
        }
        let text: String =
            proof.iter().map(|byte| format!("{byte:02x}")).collect();
        let headers = format!(
            "Content-Type: text/plain; charset=utf-8\r\n{NO_STORE}{NOSNIFF}"
        );
        out.send(200, &headers, text.as_bytes());
    }

    fn rpc(&self, request: &NativeRequest, out: &Out) {
        let refuse = |status, code, message| {
            let body = format!(
                "{{\"jsonrpc\":\"2.0\",\"error\":{{\"code\":{code},\
                 \"message\":\"{message}\"}},\"id\":null}}"
            );
            out.json((status, body.into_bytes()));
        };
        let body = request.body();
        if body.is_empty() || body.len() > RPC_BODY_MAX {
            return refuse(400, -32600, "invalid request size");
        }
        if !handlers::rpc_is_allowed(body, self.read_only) {
            return refuse(403, -32601, "UI RPC method is not allowed");
        }
        // Open the scope before looking at the stop flag. A stop from here on
        // either finds the scope to cancel, or was seen by the check.
        // SAFETY: the MCP server is live, and only this thread sends to it.
        if self.read_only {
            if !unsafe { cbm_mcp_server_request_scope_begin(self.mcp) } {
                return out.json(error_answer(503, "RPC scope unavailable"));
            }
            if self.stopped.load(Ordering::SeqCst) {
                // SAFETY: ends the scope opened above.
                unsafe { cbm_mcp_server_request_scope_end(self.mcp) };
                return;
            }
        }
        // SAFETY: the transport puts a NUL after the body. The reply is NULL
        // or a malloc string, copied before it is freed.
        let reply = unsafe {
            let reply = cbm_mcp_server_handle(self.mcp, body.as_ptr().cast());
            if self.read_only {
                cbm_mcp_server_request_scope_end(self.mcp);
            }
            let copy = (!reply.is_null())
                .then(|| CStr::from_ptr(reply).to_bytes().to_vec());
            libc::free(reply.cast());
            copy
        };
        match reply {
            Some(reply) => out.json((200, reply)),
            None => out.send(204, &out.cors, b""),
        }
    }

    /// `POST /api/index`
    fn start_index(&self, body: &[u8]) -> Answer {
        let Some(executor) = lock(&self.hooks).executor else {
            return error_answer(503, "daemon index coordinator unavailable");
        };
        if body.is_empty() || body.len() > INDEX_BODY_MAX {
            return error_answer(400, "invalid body");
        }
        let Some(json) = Json::parse(body) else {
            return error_answer(400, "invalid json");
        };
        let member = |name: &str| {
            let text = json.members()?.first(name)?.text()?;
            CString::new(text).ok()
        };
        let Some(root) = member("root_path") else {
            return error_answer(400, "missing root_path");
        };
        let project = member("project_name").unwrap_or_default();
        // SAFETY: the check reads a live C string.
        if !unsafe { cbm_is_dir(c_str(&root)) } {
            return error_answer(400, "directory not found");
        }
        // The rule that the MCP index tool applies, through the same function.
        // It is defined on resolved paths, so a link cannot change the answer.
        let mut resolved = vec![0u8; ROOT_CAP];
        let mut error = vec![0u8; ERROR_CAP];
        // SAFETY: both buffers have the size passed with them, and the
        // directories and the variable are NULL or C strings.
        let allowed = unsafe {
            if cbm_canonical_path(
                c_str(&root),
                resolved.as_mut_ptr().cast(),
                resolved.len(),
            ) == 0
            {
                return error_answer(400, "cannot resolve root_path");
            }
            cbm_workspace_root_allowed(
                resolved.as_ptr().cast(),
                cbm_workspace_home_dir(),
                cbm_workspace_cache_dir(),
                libc::getenv(c"CBM_ALLOWED_ROOT".as_ptr()),
                error.as_mut_ptr().cast(),
                error.len(),
            )
        };
        let text = |buffer: Vec<u8>| {
            CString::from_vec_with_nul(
                buffer.split_inclusive(|&byte| byte == 0).next()?.to_vec(),
            )
            .ok()
        };
        if !allowed {
            let error =
                handlers::escaped(&text(error).unwrap_or_default(), ERROR_CAP);
            let body = [br#"{"error":""#, &error[..], br#""}"#].concat();
            return (403, body);
        }
        let Some(root) = text(resolved) else {
            return error_answer(400, "root_path too long");
        };
        let mut path = Vec::new();
        ui_logs::push_escaped(&mut path, root.to_bytes());
        let project = handlers::cut(&project, 255);
        match lock(&self.jobs).start(executor, root, project) {
            Ok(slot) => {
                let head =
                    format!(r#"{{"status":"indexing","slot":{slot},"path":""#);
                (202, [head.as_bytes(), &path, br#""}"#].concat())
            }
            Err(HttpError(status, message)) => error_answer(status, message),
        }
    }

    /// Move the run state on, if it is `from`.
    fn advance(&self, from: u8, to: u8) -> bool {
        self.run_state
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Answer one request.
///
/// # Safety
/// `server` and `request` are live, and `reply` accepts `context` until this
/// returns. Only the thread that runs the server may call this.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_dispatch(
    server: *mut c_void,
    request: *const NativeRequest,
    reply: Reply,
    context: *mut c_void,
) {
    // SAFETY: the caller keeps both live through this call.
    let (server, request) = unsafe { (&*server.cast::<Server>(), &*request) };
    let mut out = Out {
        reply,
        context,
        cors: String::new(),
    };
    let result =
        catch_unwind(AssertUnwindSafe(|| server.dispatch(request, &mut out)));
    if result.is_err() {
        out.json(error_answer(500, "request failed"));
    }
}

unsafe extern "C" fn finish(
    _: *mut c_void,
    request: *const NativeRequest,
    status: c_int,
    elapsed_ms: i64,
    response_bytes: usize,
) {
    // SAFETY: the request is NULL or live through this call.
    let request = unsafe { request.as_ref() };
    if request.is_some() || status > 0 {
        let text = |field: fn(&NativeRequest) -> &[u8]| {
            let field = request.map(field).unwrap_or_default();
            CString::new(field).unwrap_or_default()
        };
        let (method, path) =
            (text(NativeRequest::method), text(NativeRequest::path));
        // SAFETY: the strings outlive the call.
        unsafe {
            cbm_log_http_request(
                c"graph_ui".as_ptr(),
                c_str(&method),
                c_str(&path),
                status,
                elapsed_ms,
                request.map_or(0, |request| request.body().len()),
                response_bytes,
            );
        }
    }
    // SAFETY: adds this thread's counters to the totals.
    unsafe { cbm_mem_class_flush_thread() };
}

/// The MCP server's own index tool. The allowlist already refuses it.
unsafe extern "C" fn refuse_index(
    _: *mut c_void,
    _: *const c_char,
    _: *const c_char,
    _: bool,
) -> *mut c_char {
    let text =
        c"UI RPC indexing is disabled; use the coordinated /api/index route";
    // SAFETY: the text is copied into the result, which the caller frees.
    unsafe { cbm_mcp_text_result(text.as_ptr(), true) }
}

fn new_server(port: c_int, read_only: bool) -> Option<Server> {
    // SAFETY: a new server without a store. It is freed below or by free.
    let mcp = unsafe { cbm_mcp_server_new(ptr::null()) };
    if mcp.is_null() {
        let reason = (c"reason", c"cannot create MCP instance");
        log::error(c"ui.http.mcp_fail", &[reason]);
        return None;
    }
    // SAFETY: the MCP server is live, and the callback needs no context.
    unsafe {
        cbm_mcp_server_set_background_tasks(mcp, false);
        cbm_mcp_server_set_index_executor(mcp, refuse_index, ptr::null_mut());
    }
    let decimal =
        |port: c_int| CString::new(port.to_string()).unwrap_or_default();
    let transport = u16::try_from(port).ok().map(Transport::bind);
    let Some(Ok(transport)) = transport else {
        log::warn(
            c"ui.unavailable",
            &[
                (c"port", &decimal(port)),
                (c"reason", c"in_use"),
                (c"hint", c"use --port=N to override"),
            ],
        );
        // SAFETY: nothing else holds it.
        unsafe { cbm_mcp_server_free(mcp) };
        return None;
    };
    // `mori ui` has to reach its signal wait even when stderr blocks.
    if !read_only {
        let port = transport.port();
        let url = CString::new(format!("http://127.0.0.1:{port}"));
        log::info(
            c"ui.serving",
            &[
                (c"url", &url.unwrap_or_default()),
                (c"port", &decimal(port)),
            ],
        );
    }
    Some(Server {
        transport,
        mcp,
        hooks: Mutex::new(Hooks {
            watcher: ptr::null_mut(),
            executor: None,
            guard: None,
            secret: None,
        }),
        jobs: Mutex::default(),
        stopped: AtomicBool::new(false),
        run_state: AtomicU8::new(IDLE),
        read_only,
    })
}

fn boxed(port: c_int, read_only: bool) -> *mut Server {
    catch_unwind(|| new_server(port, read_only))
        .ok()
        .flatten()
        .map_or(ptr::null_mut(), |server| Box::into_raw(Box::new(server)))
}

/// Bind a server to 127.0.0.1:`port`. NULL when the port is taken.
#[unsafe(no_mangle)]
extern "C" fn cbm_http_server_new(port: c_int) -> *mut Server {
    boxed(port, false)
}

/// `cbm_http_server_new` for `mori ui`: assets, graph reads and read-only RPC.
#[unsafe(no_mangle)]
extern "C" fn cbm_http_server_new_read_only(port: c_int) -> *mut Server {
    boxed(port, true)
}

impl Server {
    /// Join the index runs and clear the secret where it lies, because the
    /// allocator keeps the bytes of a freed server. False while the loop or a
    /// run still uses the server.
    fn retire(&self) -> bool {
        let state = self.run_state.load(Ordering::Acquire);
        if matches!(state, SCHEDULED | RUNNING) || !lock(&self.jobs).join() {
            return false;
        }
        if let Some(secret) = &mut lock(&self.hooks).secret {
            // SAFETY: the buffer is writable for its length.
            unsafe {
                cbm_secure_zero(secret.as_mut_ptr().cast(), secret.len());
            }
        }
        true
    }
}

/// Free a server. False, with the server untouched, while its loop is
/// scheduled or running or an index run has not ended.
///
/// # Safety
/// `server` is NULL or live, and after true nothing uses it.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_free(server: *mut Server) -> bool {
    // SAFETY: the caller passes NULL or a live server.
    let Some(borrowed) = (unsafe { server.as_ref() }) else {
        return true;
    };
    if !borrowed.retire() {
        return false;
    }
    // SAFETY: the loop and the index runs were the only other users.
    let Server { transport, mcp, .. } = *unsafe { Box::from_raw(server) };
    drop(transport);
    cbm_atlas_impact_analysis_shutdown();
    // SAFETY: this server owned the MCP server, and nothing sends to it now.
    unsafe { cbm_mcp_server_free(mcp) };
    ui_logs::cbm_ui_log_close();
    true
}

/// Ask the loop to end. Any thread may call this.
///
/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_stop(server: *const Server) {
    // SAFETY: the caller passes NULL or a live server.
    let Some(server) = (unsafe { server.as_ref() }) else {
        return;
    };
    server.stopped.store(true, Ordering::SeqCst);
    if server.read_only {
        // SAFETY: cancelling is allowed from any thread.
        unsafe { cbm_mcp_server_cancel_active(server.mcp) };
        cbm_atlas_impact_analysis_cancel();
    }
    server.transport.stop();
}

/// Claim the one run before a new thread gets the server, so that free
/// refuses from now on.
///
/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_schedule_run(
    server: *const Server,
) -> bool {
    // SAFETY: the caller passes NULL or a live server.
    unsafe { server.as_ref() }
        .is_some_and(|server| server.advance(IDLE, SCHEDULED))
}

/// Give the claim back when the thread could not start.
///
/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_cancel_scheduled_run(
    server: *const Server,
) -> bool {
    // SAFETY: the caller passes NULL or a live server.
    unsafe { server.as_ref() }
        .is_some_and(|server| server.advance(SCHEDULED, IDLE))
}

#[cfg(unix)]
unsafe extern "C" fn stop_requested(server: *mut c_void) -> bool {
    // SAFETY: run keeps the server live while git children may ask.
    unsafe { &*server.cast::<Server>() }
        .stopped
        .load(Ordering::SeqCst)
}

/// Serve requests until stop.
///
/// # Safety
/// `server` is NULL or live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_run(server: *const Server) {
    let context = server.cast_mut().cast::<c_void>();
    // SAFETY: the caller passes NULL or a live server.
    let Some(server) = (unsafe { server.as_ref() }) else {
        return;
    };
    if !server.advance(SCHEDULED, RUNNING) {
        return;
    }
    #[cfg(unix)]
    if server.read_only {
        // SAFETY: the server outlives the callback, which is cleared below.
        unsafe {
            cbm_git_context_set_capture_cancel(Some(stop_requested), context);
        }
    }
    server
        .transport
        .run(context, cbm_http_server_dispatch, finish);
    #[cfg(unix)]
    if server.read_only {
        // SAFETY: clears the callback set above.
        unsafe { cbm_git_context_set_capture_cancel(None, ptr::null_mut()) };
    }
    // SAFETY: adds this thread's counters to the totals.
    unsafe { cbm_mem_class_flush_thread() };
    // From here on the server may be freed.
    server.run_state.store(COMPLETED, Ordering::Release);
}

/// What the loop is doing, for tests that wait for a phase.
///
/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_activity_for_test(
    server: *const Server,
) -> c_int {
    // SAFETY: the caller passes NULL or a live server.
    unsafe { server.as_ref() }.map_or(0, |server| server.transport.activity())
}

/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_is_running(server: *const Server) -> bool {
    !server.is_null()
}

/// The bound port, which is the system's choice after port 0.
///
/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_port(server: *const Server) -> c_int {
    // SAFETY: the caller passes NULL or a live server.
    unsafe { server.as_ref() }.map_or(-1, Server::port)
}

/// # Safety
/// `server` is NULL or live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_set_recv_deadline_ms(
    server: *const Server,
    ms: c_int,
) {
    // SAFETY: the caller passes NULL or a live server.
    if let Some(server) = unsafe { server.as_ref() } {
        server.transport.set_receive_ms(ms);
    }
}

/// Borrow the watcher that deletions and health checks refer to.
///
/// # Safety
/// `server` is NULL or live, and the watcher outlives its loop.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_set_watcher(
    server: *const Server,
    watcher: *mut c_void,
) {
    // SAFETY: the caller passes NULL or a live server.
    if let Some(server) = unsafe { server.as_ref() } {
        lock(&server.hooks).watcher = watcher;
    }
}

/// Set the callback that runs an index and blocks until it ends.
///
/// # Safety
/// `server` is NULL or live. The callback accepts `context` on any thread
/// until the server is freed.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_set_index_executor(
    server: *const Server,
    executor: Option<IndexExecutor>,
    context: *mut c_void,
) {
    // SAFETY: the caller passes NULL or a live server.
    if let Some(server) = unsafe { server.as_ref() } {
        lock(&server.hooks).executor =
            executor.map(|run| Executor { run, context });
    }
}

/// Set the gate for changes to a project, here and in `/rpc`. A `begin` that
/// returns false makes the UI say that the project is busy.
///
/// # Safety
/// `server` is NULL or live, and has not started its loop. The callbacks
/// accept `context` until the server is freed.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_set_project_mutation_guard(
    server: *const Server,
    begin: Option<MutationBegin>,
    end: Option<MutationEnd>,
    context: *mut c_void,
) {
    // SAFETY: the caller passes NULL or a live server.
    let Some(server) = (unsafe { server.as_ref() }) else {
        return;
    };
    let guard = match (begin, end) {
        (Some(begin), Some(end)) => Some(Guard {
            begin,
            end,
            context,
        }),
        (None, None) => None,
        _ => return,
    };
    lock(&server.hooks).guard = guard;
    let context = guard.map_or(ptr::null_mut(), |guard| guard.context);
    // SAFETY: the MCP server is live, and the callbacks outlive it.
    unsafe {
        cbm_mcp_server_set_project_mutation_guard(
            server.mcp, begin, end, context,
        );
        cbm_mcp_server_set_project_mutation_try_guard(server.mcp, begin);
    }
}

/// Copy the daemon's 32-byte readiness secret. Ignored once a run is claimed.
///
/// # Safety
/// `server` is NULL or live, and `secret` is NULL or has 32 bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_set_readiness_secret(
    server: *const Server,
    secret: *const [u8; 32],
) {
    // SAFETY: the caller passes NULL or live pointers.
    let (server, secret) = unsafe { (server.as_ref(), secret.as_ref()) };
    if let (Some(server), Some(secret)) = (server, secret)
        && server.run_state.load(Ordering::Acquire) == IDLE
    {
        lock(&server.hooks).secret = Some(*secret);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Free calls `retire` before it gives the server back to the allocator.
    #[test]
    fn retire_clears_the_secret_in_place() {
        let server = new_server(0, false).unwrap();
        // SAFETY: the server is live, and the secret has 32 bytes.
        unsafe { cbm_http_server_set_readiness_secret(&server, &[0x5a; 32]) };
        server.run_state.store(RUNNING, Ordering::SeqCst);
        assert!(!server.retire());
        assert_eq!(lock(&server.hooks).secret, Some([0x5a; 32]));
        server.run_state.store(COMPLETED, Ordering::SeqCst);
        assert!(server.retire());
        assert_eq!(lock(&server.hooks).secret, Some([0; 32]));
        // SAFETY: this server owned the MCP server, and nothing uses it now.
        unsafe { cbm_mcp_server_free(server.mcp) };
    }

    #[test]
    fn json_content_types() {
        for (kind, expected) in [
            ("application/json", true),
            ("APPLICATION/Json \t; charset=utf-8", true),
            ("application/json  ", true),
            ("application/jsonp", false),
            ("application/json x", false),
            ("application/jso", false),
            ("text/plain", false),
            ("", false),
        ] {
            assert_eq!(is_json(kind.as_bytes()), expected, "{kind}");
        }
    }

    /// One local inference server, and the model host with its download
    /// host. Scripts stay local.
    #[test]
    fn the_page_connects_only_to_the_listed_hosts() {
        for part in [
            "connect-src 'self' http://127.0.0.1:4141 https://huggingface.co \
             https://us.aws.cdn.hf.co;",
            "script-src 'self' 'wasm-unsafe-eval';",
            "worker-src 'self' blob:;",
            "object-src 'none';",
            "frame-ancestors 'none'",
        ] {
            assert!(CSP.contains(part), "{part}");
        }
        assert_eq!(CSP.matches("://").count(), 3);
        for part in ["*", "'unsafe-eval'", "ws:", "wss:"] {
            assert!(!CSP.contains(part), "{part}");
        }
    }

    #[test]
    fn a_challenge_is_64_lowercase_hex_digits() {
        let digits = "0123456789abcdef".repeat(4);
        let digest = hex_digest(digits.as_bytes()).unwrap();
        assert_eq!(digest[..4], [0x01, 0x23, 0x45, 0x67]);
        for text in [
            &digits[1..],
            &digits[2..],
            &format!("{digits}0"),
            &digits.to_uppercase(),
            &digits.replace('f', "g"),
            "",
        ] {
            assert!(hex_digest(text.as_bytes()).is_none(), "{text}");
        }
    }
}
