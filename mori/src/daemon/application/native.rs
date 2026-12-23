//! The C this module calls, and small owners for what it returns.

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_uint, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{self, NonNull};
use std::time::Duration;

use super::json::string_arg;
use crate::ffi_output;

pub(super) const PATH_CAP: usize = 4096;
pub(super) const GENERATION_CAP: usize = 128;
/// Job and recovery threads use the stack size of the request threads.
const THREAD_STACK: usize = 256 * 1024;
const STORE_OK: c_int = 0;
const STORE_NOT_FOUND: c_int = -2;
const PATH_INFO_OK: c_int = 0;
const PATH_INFO_ABSENT: c_int = -2;
const MKDIR_FOLLOW_OWNED: c_uint = 1;
const MEM_CLASS_STORE: c_int = 10;
const LOCK_OK: c_int = 0;
const LOCK_BUSY: c_int = 1;
const COORDINATION_CLEANUP_MS: u32 = 500;

macro_rules! opaque {
    ($($name:ident),* $(,)?) => {$(
        #[repr(C)]
        pub(super) struct $name {
            _opaque: [u8; 0],
        }
    )*};
}
opaque!(
    Client,
    Config,
    McpServer,
    Store,
    StoreScope,
    Watcher,
    WorkerHandle,
);

// The entry module declares functions of these with untyped handles.
type LockLease = c_void;
pub(super) type LockManager = c_void;

#[repr(C)]
#[derive(Default)]
struct PathInfo {
    is_regular: bool,
    is_directory: bool,
    is_symlink: bool,
    size: i64,
    mtime_ns: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Limit {
    enabled: bool,
    value: u64,
}

/// `cbm_index_resource_policy_t`.
#[repr(C)]
#[derive(Default)]
pub(super) struct Policy([Limit; 4]);

#[repr(C)]
#[derive(Clone, Copy)]
struct Violation {
    resource: c_int,
    observed: u64,
    limit: u64,
}

/// `cbm_index_worker_result_t`.
#[repr(C)]
#[derive(Clone)]
pub(super) struct WorkerResult {
    pub(super) outcome: c_int,
    pub(super) exit_code: c_int,
    pub(super) term_signal: c_int,
    pub(super) cancellation_requested: bool,
    forced: bool,
    pub(super) tree_quiesced: bool,
    pub(super) supervision_failed: bool,
    pub(super) response_missing: bool,
    pub(super) last_phase: [c_char; 128],
    pub(super) worker_log: [c_char; 4096],
    response_rejected: bool,
    violation: Violation,
    resource_probe_failed: bool,
    publication_committed: bool,
    pub(super) response: *mut c_char,
}

pub(super) const OUTCOME_EXIT_NONZERO: c_int = 1;
pub(super) const OUTCOME_CRASH: c_int = 2;
pub(super) const OUTCOME_HANG: c_int = 3;
const OUTCOME_KILLED: c_int = 4;

impl WorkerResult {
    pub(super) fn cancelled() -> Self {
        Self {
            outcome: OUTCOME_KILLED,
            exit_code: -1,
            term_signal: 0,
            cancellation_requested: true,
            forced: false,
            tree_quiesced: true,
            supervision_failed: false,
            response_missing: false,
            last_phase: [0; 128],
            worker_log: [0; 4096],
            response_rejected: false,
            violation: Violation {
                resource: 0,
                observed: 0,
                limit: 0,
            },
            resource_probe_failed: false,
            publication_committed: false,
            response: ptr::null_mut(),
        }
    }
}

/// `cbm_mcp_index_request_facts_t`.
#[repr(C)]
#[derive(Default)]
pub(super) struct RequestFacts {
    serving_index_existed: bool,
    publication_committed: bool,
}

#[repr(C)]
struct StoredProject {
    name: *const c_char,
    indexed_at: *const c_char,
    root_path: *const c_char,
}

/// `cbm_ui_config_t`.
#[repr(C)]
#[derive(Default)]
pub(super) struct UiSettings {
    pub(super) enabled: bool,
    pub(super) port: c_int,
}

/// `cbm_jsonrpc_request_t`.
#[repr(C)]
pub(super) struct RpcRequest {
    jsonrpc: *const c_char,
    pub(super) method: *const c_char,
    pub(super) id: i64,
    pub(super) id_str: *const c_char,
    pub(super) has_id: bool,
    params_raw: *const c_char,
}

/// `cbm_jsonrpc_response_t`.
#[repr(C)]
pub(super) struct RpcResponse {
    pub(super) id: i64,
    pub(super) id_str: *const c_char,
    pub(super) result_json: *const c_char,
    pub(super) error_json: *const c_char,
    pub(super) error_code: c_int,
}

/// `cbm_mcp_watch_status_t`.
#[repr(C)]
pub(super) struct WatchStatus {
    pub(super) watched: bool,
    pub(super) reason: *const c_char,
    pub(super) strategy: *const c_char,
    pub(super) poll_interval_ms: c_int,
    pub(super) last_scan_unix_s: i64,
    pub(super) index_failures: c_int,
}

/// `cbm_watcher_project_info_t`.
#[repr(C)]
#[derive(Default)]
pub(super) struct WatchInfo {
    pub(super) strategy: c_int,
    pub(super) poll_interval_ms: c_int,
    pub(super) last_scan_unix_s: i64,
    pub(super) index_failures: c_int,
}

pub(super) type MutationBegin =
    unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;
pub(super) type MutationEnd = unsafe extern "C" fn(*mut c_void, *const c_char);
pub(super) type ClientVisitor = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const *const c_char,
    c_int,
);

type ThreadEntry = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type LogLine = unsafe extern "C" fn(*const c_char, *mut c_void);

// Other modules declare some of these with their own handle types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_now_ms() -> u64;
    fn cbm_thread_create(
        thread: *mut Thread,
        stack: usize,
        entry: ThreadEntry,
        context: *mut c_void,
    ) -> c_int;
    fn cbm_thread_join(thread: *mut Thread) -> c_int;
    fn cbm_mem_class_flush_thread();
    fn cbm_free(class: c_int, block: *mut c_void);
    fn cbm_safe_getenv(
        name: *const c_char,
        out: *mut c_char,
        capacity: usize,
        fallback: *const c_char,
    ) -> *const c_char;

    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_path_info_utf8(path: *const c_char, info: *mut PathInfo) -> c_int;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> c_int;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    fn cbm_mkdir_p_ex(path: *const c_char, mode: c_int, policy: c_uint) -> bool;
    fn cbm_project_name_with_override(
        root: *const c_char,
        name: *const c_char,
    ) -> *mut c_char;
    fn cbm_project_name_from_path(path: *const c_char) -> *mut c_char;
    fn cbm_project_name_sanitize(name: *const c_char) -> *mut c_char;
    fn cbm_validate_project_name(name: *const c_char) -> bool;
    fn cbm_is_project_index_db(name: *const c_char) -> bool;
    fn cbm_workspace_home_dir() -> *const c_char;
    fn cbm_workspace_cache_dir() -> *const c_char;
    fn cbm_workspace_root_allowed(
        path: *const c_char,
        home: *const c_char,
        cache: *const c_char,
        allowed: *const c_char,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;

    fn cbm_store_open_path_query_nowait(path: *const c_char) -> *mut Store;
    fn cbm_store_close(store: *mut Store);
    fn cbm_store_generation(
        store: *mut Store,
        out: *mut c_char,
        capacity: usize,
    ) -> c_int;
    fn cbm_store_meta_get(
        store: *mut Store,
        key: *const c_char,
        out: *mut *mut c_char,
    ) -> c_int;
    fn cbm_store_get_project(
        store: *mut Store,
        name: *const c_char,
        out: *mut StoredProject,
    ) -> c_int;
    fn cbm_project_free_fields(project: *mut StoredProject);
    fn cbm_store_read_scope_close(scope: *mut StoreScope) -> c_int;
    fn cbm_cross_repo_open_graph_snapshot(
        store: *mut Store,
        scope: *mut *mut StoreScope,
    ) -> bool;
    fn cbm_cross_repo_read_reverse_pending(
        store: *mut Store,
        project: *const c_char,
        pending: *mut bool,
    ) -> bool;
    fn cbm_store_inputs_moved(store: *mut Store, project: *const c_char)
    -> bool;
    fn cbm_cross_repo_read_generation(
        project: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> bool;

    fn cbm_project_lock_acquire(
        manager: *mut LockManager,
        project: *const c_char,
        deadline: u64,
        token: *const c_void,
        lease: *mut *mut LockLease,
    ) -> c_int;
    fn cbm_project_lock_try_acquire(
        manager: *mut LockManager,
        project: *const c_char,
        lease: *mut *mut LockLease,
    ) -> c_int;
    fn cbm_project_lock_lease_release(lease: *mut *mut LockLease) -> c_int;

    fn cbm_config_open(cache: *const c_char) -> *mut Config;
    fn cbm_config_close(config: *mut Config);
    fn cbm_config_get_bool_set(
        config: *mut Config,
        key: *const c_char,
        value: *mut bool,
    ) -> bool;
    fn cbm_config_load_index_policy(
        config: *mut Config,
        policy: *mut Policy,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_index_policy_key_count() -> usize;
    fn cbm_index_policy_key_at(index: usize) -> *const c_char;
    fn cbm_index_policy_format(
        policy: *const Policy,
        key: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_index_policy_worker_enabled(policy: *const Policy) -> bool;
    fn cbm_mcp_index_policy_from_internal_args(
        args: *const c_char,
        policy: *mut Policy,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_mcp_text_result(text: *const c_char, is_error: bool) -> *mut c_char;
    fn cbm_proc_outcome_str(outcome: c_int) -> *const c_char;
    fn cbm_http_server_resolve_binary_path(
        argv0: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> bool;

    fn cbm_index_worker_start_with_policy_log(
        args: *const c_char,
        memory_budget: usize,
        policy: *const Policy,
        single_thread: bool,
        marker: *const c_char,
        quarantine: *const c_char,
        log: LogLine,
        context: *mut c_void,
        duration_origin_ms: u64,
        handle: *mut *mut WorkerHandle,
    ) -> c_int;
    fn cbm_index_worker_poll(
        handle: *mut WorkerHandle,
        result: *mut *const WorkerResult,
    ) -> c_int;
    fn cbm_index_worker_request_cancel(handle: *mut WorkerHandle) -> bool;
    fn cbm_index_worker_log_path(handle: *const WorkerHandle) -> *const c_char;
    fn cbm_index_worker_destroy(handle: *mut WorkerHandle);
}

// Calls that need no wrapper: each caller states why its pointers are live.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    pub(super) fn cbm_mem_budget() -> usize;
    pub(super) fn cbm_graph_mem_cached_bytes() -> usize;
    pub(super) fn cbm_secure_zero(buffer: *mut c_void, length: usize);
    pub(super) fn cbm_hmac_sha256(
        key: *const c_void,
        key_length: usize,
        data: *const c_void,
        length: usize,
        out: *mut u8,
    );
    pub(super) fn cbm_ui_config_load(config: *mut UiSettings);
    pub(super) fn cbm_ui_config_save(config: *const UiSettings) -> bool;
    pub(super) fn cbm_config_get_bool(
        config: *mut Config,
        key: *const c_char,
        default: bool,
    ) -> bool;
    pub(super) fn cbm_config_get_int(
        config: *mut Config,
        key: *const c_char,
        default: c_int,
    ) -> c_int;
    pub(super) fn cbm_git_is_linked_worktree(path: *const c_char) -> bool;

    pub(super) fn cbm_watcher_watch(
        watcher: *mut Watcher,
        project: *const c_char,
        root: *const c_char,
    ) -> bool;
    pub(super) fn cbm_watcher_indexed(
        watcher: *mut Watcher,
        project: *const c_char,
        inputs_moved: bool,
    );
    pub(super) fn cbm_watcher_watch_named(
        watcher: *mut Watcher,
        project: *const c_char,
        root: *const c_char,
    ) -> bool;
    pub(super) fn cbm_watcher_set_named(
        watcher: *mut Watcher,
        project: *const c_char,
        named: bool,
    ) -> bool;
    pub(super) fn cbm_watcher_unwatch(
        watcher: *mut Watcher,
        project: *const c_char,
    );
    pub(super) fn cbm_watcher_project_info(
        watcher: *mut Watcher,
        project: *const c_char,
        info: *mut WatchInfo,
    ) -> bool;
    pub(super) fn cbm_watcher_set_project_mutation_guard(
        watcher: *mut Watcher,
        begin: Option<MutationBegin>,
        end: Option<MutationEnd>,
        pruned: Option<MutationEnd>,
        context: *mut c_void,
    );

    pub(super) fn cbm_hook_path_is_abs(path: *const c_char) -> bool;
    pub(super) fn cbm_hook_augment_invocation_supported(
        event: *const c_char,
        dialect: *const c_char,
    ) -> bool;
    pub(super) fn cbm_hook_augment_process_for(
        server: *mut McpServer,
        input: *const c_char,
        event: *const c_char,
        dialect: *const c_char,
    ) -> *mut c_char;

    pub(super) fn cbm_jsonrpc_parse(
        line: *const c_char,
        out: *mut RpcRequest,
    ) -> c_int;
    pub(super) fn cbm_jsonrpc_request_free(request: *mut RpcRequest);
    pub(super) fn cbm_jsonrpc_format_response(
        response: *const RpcResponse,
    ) -> *mut c_char;
    pub(super) fn cbm_mcp_handle_tool(
        server: *mut McpServer,
        tool: *const c_char,
        args: *const c_char,
    ) -> *mut c_char;
    pub(super) fn cbm_mcp_tool_result_add_notice(
        result: *mut c_char,
        notice: *const c_char,
    ) -> *mut c_char;
    pub(super) fn cbm_mcp_auto_index_within_file_limit(
        root: *const c_char,
        limit: c_int,
        count: *mut c_int,
    ) -> bool;
    pub(super) fn cbm_mcp_ignore_worktrees_enabled(
        server: *const McpServer,
    ) -> bool;
    pub(super) fn cbm_mcp_supervised_result_disposition(
        spawn_result: c_int,
        result: *const WorkerResult,
    ) -> c_int;
    pub(super) fn cbm_mcp_index_request_facts_begin(
        args: *const c_char,
        facts: *mut RequestFacts,
    );
    pub(super) fn cbm_mcp_index_request_facts_record(
        facts: *mut RequestFacts,
        result: *const WorkerResult,
    );
    pub(super) fn cbm_mcp_index_worker_resource_response(
        args: *const c_char,
        result: *const WorkerResult,
        facts: *const RequestFacts,
    ) -> *mut c_char;
    pub(super) fn cbm_index_worker_now_ms() -> u64;

    pub(super) fn cbm_mcp_server_new(store: *const c_char) -> *mut McpServer;
    pub(super) fn cbm_mcp_server_free(server: *mut McpServer);
    pub(super) fn cbm_mcp_server_store(server: *mut McpServer) -> *mut c_void;
    pub(super) fn cbm_mcp_server_release_pristine_memory_store(
        server: *mut McpServer,
    ) -> bool;
    pub(super) fn cbm_mcp_server_handle(
        server: *mut McpServer,
        line: *const c_char,
    ) -> *mut c_char;
    pub(super) fn cbm_mcp_server_cancel_active(server: *mut c_void) -> bool;
    pub(super) fn cbm_mcp_server_request_scope_begin(
        server: *mut McpServer,
    ) -> bool;
    pub(super) fn cbm_mcp_server_request_scope_end(server: *mut McpServer);
    pub(super) fn cbm_mcp_server_session_root(
        server: *const McpServer,
    ) -> *const c_char;
    pub(super) fn cbm_mcp_server_session_project(
        server: *const McpServer,
    ) -> *const c_char;
    pub(super) fn cbm_mcp_server_allowed_root(
        server: *const McpServer,
    ) -> *const c_char;
    pub(super) fn cbm_mcp_server_set_session_context(
        server: *mut McpServer,
        root: *const c_char,
        allowed: *const c_char,
    ) -> bool;
    pub(super) fn cbm_mcp_server_set_tool_profile(
        server: *mut McpServer,
        profile: c_int,
    );
    pub(super) fn cbm_mcp_server_set_background_tasks(
        server: *mut McpServer,
        enabled: bool,
    );
    pub(super) fn cbm_mcp_server_set_config(
        server: *mut McpServer,
        config: *mut Config,
    );
    pub(super) fn cbm_mcp_server_set_watch_status_provider(
        server: *mut McpServer,
        provider: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *mut WatchStatus,
        ),
        context: *mut c_void,
    );
    pub(super) fn cbm_mcp_server_set_index_executor(
        server: *mut McpServer,
        executor: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *const c_char,
            bool,
        ) -> *mut c_char,
        context: *mut c_void,
    );
    pub(super) fn cbm_mcp_server_set_index_status_provider(
        server: *mut McpServer,
        provider: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
        ) -> *mut c_char,
        context: *mut c_void,
    );
    pub(super) fn cbm_mcp_server_set_index_named_owner(
        server: *mut McpServer,
        resolve: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *mut *mut c_char,
        ) -> bool,
        context: *mut c_void,
    );
    pub(super) fn cbm_mcp_server_set_project_mutation_guard(
        server: *mut c_void,
        begin: MutationBegin,
        end: MutationEnd,
        context: *mut c_void,
    );
    pub(super) fn cbm_mcp_server_set_project_mutation_try_guard(
        server: *mut c_void,
        begin: MutationBegin,
    );

    pub(super) fn cbm_cross_repo_visit_stale_clients(
        provider: *const c_char,
        generation: *const c_char,
        visitor: ClientVisitor,
        context: *mut c_void,
        cancelled: *const c_int,
    ) -> bool;
    pub(super) fn cbm_cross_repo_reconcile_published(
        project: *const c_char,
        cancelled: *const c_int,
    ) -> bool;
    pub(super) fn cbm_cross_repo_repair_saved(
        project: *const c_char,
        cancelled: *const c_int,
    ) -> bool;

    pub(super) fn cbm_daemon_runtime_client_application_request(
        client: *mut Client,
        request: *const c_void,
        length: u32,
        response: *mut *mut u8,
        response_length: *mut u32,
        timeout_ms: u32,
    ) -> c_int;
    pub(super) fn cbm_daemon_runtime_client_application_request_tagged(
        client: *mut Client,
        token: u64,
        request: *const c_void,
        length: u32,
        response: *mut *mut u8,
        response_length: *mut u32,
        sent: *mut bool,
        timeout_ms: u32,
    ) -> c_int;
}

/// Lend a string to C for one call.
pub(super) fn lend(text: &CStr) -> *const c_char {
    ffi_output::c_str(text)
}

pub(super) fn lend_optional(text: Option<&CStr>) -> *const c_char {
    text.map_or(ptr::null(), lend)
}

/// # Safety
/// `text` is null or a C string that lives as long as the caller uses it.
pub(super) unsafe fn borrow<'a>(text: *const c_char) -> Option<&'a CStr> {
    // SAFETY: the caller vouches for a non-null string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

/// The string in a C character array.
pub(super) fn array_text(chars: &[c_char]) -> &[u8] {
    // SAFETY: c_char and u8 have the same layout.
    let bytes = unsafe {
        std::slice::from_raw_parts(chars.as_ptr().cast::<u8>(), chars.len())
    };
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

/// Text the daemon wrote itself, cut at the first NUL if it has one.
pub(super) fn c_string(text: impl Into<Vec<u8>>) -> CString {
    let mut bytes = text.into();
    if let Some(end) = bytes.iter().position(|&byte| byte == 0) {
        bytes.truncate(end);
    }
    CString::new(bytes).unwrap_or_default()
}

/// A string from C's allocator. Its new owner calls `free`.
pub(super) struct CText(NonNull<c_char>);

impl CText {
    /// # Safety
    /// `text` is null or an owned C string that `free` accepts.
    pub(super) unsafe fn new(text: *mut c_char) -> Option<Self> {
        NonNull::new(text).map(Self)
    }

    pub(super) fn copy(text: &CStr) -> Option<Self> {
        // SAFETY: strdup copies the live string or returns null.
        unsafe { Self::new(libc::strdup(lend(text))) }
    }

    pub(super) fn as_c_str(&self) -> &CStr {
        // SAFETY: self owns the string.
        unsafe { CStr::from_ptr(self.0.as_ptr()) }
    }

    pub(super) fn into_raw(self) -> *mut c_char {
        std::mem::ManuallyDrop::new(self).0.as_ptr()
    }
}

impl Drop for CText {
    fn drop(&mut self) {
        // SAFETY: self owns the allocation.
        unsafe { libc::free(self.0.as_ptr().cast()) };
    }
}

pub(super) fn into_raw(text: Option<CText>) -> *mut c_char {
    text.map_or(ptr::null_mut(), CText::into_raw)
}

pub(super) fn tool_result(text: &CStr, is_error: bool) -> Option<CText> {
    // SAFETY: C copies the live text into an owned result, or returns null.
    unsafe { CText::new(cbm_mcp_text_result(lend(text), is_error)) }
}

#[derive(Clone, Copy)]
#[repr(i32)]
pub(super) enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

const MAX_FIELDS: usize = 4;

/// Write one structured line to the daemon log.
pub(super) fn log<const N: usize>(
    level: Level,
    message: &CStr,
    fields: [(&CStr, &CStr); N],
) {
    const { assert!(N <= MAX_FIELDS) };
    let mut args = [ptr::null(); 2 * MAX_FIELDS];
    for (slot, text) in args
        .iter_mut()
        .zip(fields.into_iter().flat_map(|(k, v)| [k, v]))
    {
        *slot = lend(text);
    }
    let [a, b, c, d, e, f, g, h] = args;
    let end = ptr::null::<c_char>();
    // SAFETY: the arguments are live strings, and the list ends at the first
    // null key.
    unsafe {
        cbm_log(level as c_int, lend(message), a, b, c, d, e, f, g, h, end);
    }
}

pub(super) fn now_ms() -> u64 {
    // SAFETY: reads the process clock.
    unsafe { cbm_now_ms() }
}

pub(super) fn deadline_after(timeout_ms: u32) -> u64 {
    now_ms().saturating_add(timeout_ms.into())
}

pub(super) fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

pub(super) fn utc_now() -> String {
    // SAFETY: all-zero is a valid tm, and gmtime_r writes only to it.
    unsafe {
        let now = libc::time(ptr::null_mut());
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::gmtime_r(&now, &mut parts).is_null() {
            return String::new();
        }
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            parts.tm_year + 1900,
            parts.tm_mon + 1,
            parts.tm_mday,
            parts.tm_hour,
            parts.tm_min,
            parts.tm_sec
        )
    }
}

/// End the process when a cleanup cannot finish. Going on would lose the only
/// handle that can retry it, or make a held project look free.
pub(super) fn force_terminate(component: &CStr) -> ! {
    log(
        Level::Error,
        c"daemon.forced_shutdown",
        [(c"component", component)],
    );
    // SAFETY: flushes every open stream and ends the process.
    unsafe {
        libc::fflush(ptr::null_mut());
        libc::_exit(libc::EXIT_FAILURE)
    }
}

/// Run `call` with a zeroed buffer of `capacity` bytes and return the string
/// it leaves there when it reports success.
fn read_text(
    capacity: usize,
    call: impl FnOnce(*mut c_char, usize) -> bool,
) -> Option<CString> {
    let mut buffer = vec![0u8; capacity];
    if !call(buffer.as_mut_ptr().cast(), capacity) {
        return None;
    }
    CStr::from_bytes_until_nul(&buffer).ok().map(CStr::to_owned)
}

/// A set, non-empty environment variable.
pub(super) fn env(name: &CStr) -> Option<CString> {
    // SAFETY: C writes a terminated string within the capacity.
    read_text(PATH_CAP, |out, capacity| unsafe {
        !cbm_safe_getenv(lend(name), out, capacity, ptr::null()).is_null()
    })
    .filter(|value| !value.is_empty())
}

/// An upgrade can remove or replace the file this daemon runs from. The worker
/// checks that file, so none can start until a new daemon does.
pub(super) fn own_binary_gone() -> bool {
    // SAFETY: C writes a terminated path within the capacity on success.
    read_text(PATH_CAP, |out, capacity| unsafe {
        cbm_http_server_resolve_binary_path(ptr::null(), out, capacity)
    })
    .is_none_or(|path| path.as_c_str() == c"/proc/self/exe")
}

pub(super) fn cache_dir() -> Option<&'static CStr> {
    // SAFETY: the resolved directory lives as long as the process.
    unsafe { borrow(cbm_resolve_cache_dir()) }
}

/// A path shorter than the C path buffers.
fn bounded(path: Vec<u8>) -> Option<CString> {
    CString::new(path)
        .ok()
        .filter(|path| (1..PATH_CAP).contains(&path.count_bytes()))
}

pub(super) fn db_path(project: &CStr) -> Option<CString> {
    let cache = cache_dir()?.to_bytes();
    bounded([cache, b"/", project.to_bytes(), b".db"].concat())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Absent,
    /// It exists or might, but could not be read.
    Unavailable,
    File,
    Directory,
    Other,
}

/// What a path is. A symlink is not followed.
pub(super) fn path_kind(path: &CStr) -> Kind {
    let mut info = PathInfo::default();
    // SAFETY: C reads the live path and fills the info.
    match unsafe { cbm_path_info_utf8(lend(path), &mut info) } {
        PATH_INFO_OK if info.is_regular => Kind::File,
        PATH_INFO_OK if info.is_directory => Kind::Directory,
        PATH_INFO_OK => Kind::Other,
        PATH_INFO_ABSENT => Kind::Absent,
        _ => Kind::Unavailable,
    }
}

pub(super) fn db_exists(project: &CStr) -> bool {
    !project.is_empty()
        && db_path(project).is_some_and(|path| path_kind(&path) == Kind::File)
}

pub(super) fn canonical_path(path: &CStr) -> Option<CString> {
    // SAFETY: C writes a terminated path within the capacity on success.
    read_text(PATH_CAP, |out, capacity| unsafe {
        cbm_canonical_path(lend(path), out, capacity) != 0
    })
}

pub(super) fn canonical_directory(path: &CStr) -> Option<CString> {
    canonical_path(path).filter(|path| path_kind(path) == Kind::Directory)
}

pub(super) fn normalize_separators(path: &[u8]) -> Vec<u8> {
    let mut path = c_string(path).into_bytes_with_nul();
    ffi_output::bytes(&path);
    // SAFETY: C rewrites the terminated string in place, never longer.
    unsafe { cbm_normalize_path_sep(path.as_mut_ptr().cast()) };
    let end = path.iter().position(|&byte| byte == 0);
    path.truncate(end.unwrap_or(path.len()));
    path
}

pub(super) fn file_path(path: &CStr) -> &Path {
    Path::new(OsStr::from_bytes(path.to_bytes()))
}

/// Create a private, empty file for one recovery run.
pub(super) fn recovery_file(kind: &str) -> Option<CString> {
    let cache = match env(c"CBM_CACHE_DIR") {
        Some(cache) => Some(cache.into_bytes()),
        None => env(c"HOME").or_else(|| env(c"USERPROFILE")).map(|home| {
            [home.to_bytes(), b"/.cache/codebase-memory-mcp"].concat()
        }),
    };
    let directory = match cache {
        Some(cache) => {
            let mut path = normalize_separators(&cache);
            path.extend(b"/logs");
            let path = bounded(path)?;
            // SAFETY: the path is live for the call.
            if !unsafe { cbm_mkdir_p_ex(lend(&path), 0o700, MKDIR_FOLLOW_OWNED) }
            {
                return None;
            }
            path.into_bytes()
        }
        None => b"/tmp".to_vec(),
    };
    let name = format!("/.daemon-index-{kind}-XXXXXX");
    let mut path = bounded([&directory[..], name.as_bytes()].concat())?
        .into_bytes_with_nul();
    ffi_output::bytes(&path);
    // SAFETY: C replaces the XXXXXX of the terminated template in place and
    // returns an open descriptor that this function owns.
    unsafe {
        let descriptor = libc::mkstemp(path.as_mut_ptr().cast());
        if descriptor < 0 {
            return None;
        }
        libc::close(descriptor);
    }
    CString::from_vec_with_nul(path).ok()
}

/// The project an index request is about: its `name`, or the root's own name.
pub(super) fn project_key(root: Option<&CStr>, args: &CStr) -> Option<CString> {
    let name = string_arg(args.to_bytes(), "name").map(c_string);
    // SAFETY: C reads the live strings and returns an owned name or null.
    unsafe {
        CText::new(cbm_project_name_with_override(
            lend_optional(root),
            lend_optional(name.as_deref()),
        ))
    }
    .map(|key| key.as_c_str().to_owned())
}

/// Whether `name` is not what the root's path alone would give.
pub(super) fn is_custom_project(name: &CStr, root: &CStr) -> bool {
    // SAFETY: C reads the live path and returns an owned name or null.
    let default = unsafe { CText::new(cbm_project_name_from_path(lend(root))) };
    !name.is_empty() && default.is_none_or(|own| own.as_c_str() != name)
}

pub(super) fn is_sanitized_project(name: &CStr) -> bool {
    // SAFETY: C reads the live name and returns an owned one or null.
    unsafe { CText::new(cbm_project_name_sanitize(lend(name))) }
        .is_some_and(|safe| safe.as_c_str() == name)
}

pub(super) fn is_valid_project(name: &CStr) -> bool {
    // SAFETY: C reads the live name.
    unsafe { cbm_validate_project_name(lend(name)) }
}

/// The names of every project with a database in the cache directory. `None`
/// when the directory cannot be opened.
pub(super) fn indexed_projects(
    stopping: impl Fn() -> bool,
) -> Option<Vec<CString>> {
    let entries = std::fs::read_dir(file_path(cache_dir()?)).ok()?;
    let mut projects = Vec::new();
    for entry in entries {
        if stopping() {
            break;
        }
        // The C reader ended its listing on a read error.
        let Ok(entry) = entry else { break };
        let name = c_string(entry.file_name().as_bytes());
        // SAFETY: C reads the live name.
        if !unsafe { cbm_is_project_index_db(lend(&name)) } {
            continue;
        }
        let project =
            c_string(name.to_bytes().strip_suffix(b".db").unwrap_or_default());
        if is_valid_project(&project) {
            projects.push(project);
        }
    }
    Some(projects)
}

/// Whether policy lets the daemon work on this root by itself.
pub(super) fn root_allowed(
    root: &CStr,
    allowed: *const c_char,
) -> Result<(), CString> {
    let mut error = [0u8; 1024];
    // SAFETY: the strings are live, and C writes the reason within capacity.
    // `allowed` is null or a live string of the session or the environment.
    let granted = unsafe {
        cbm_workspace_root_allowed(
            lend(root),
            cbm_workspace_home_dir(),
            cbm_workspace_cache_dir(),
            allowed,
            error.as_mut_ptr().cast(),
            error.len(),
        )
    };
    if granted {
        Ok(())
    } else {
        Err(c_string(&error[..]))
    }
}

/// The index limits as an internal request carries them.
pub(super) fn policy_from_args(args: &CStr) -> Result<Policy, CString> {
    let mut policy = Policy::default();
    let mut error = [0u8; 256];
    // SAFETY: C reads the live arguments and fills the policy or the error.
    let valid = unsafe {
        cbm_mcp_index_policy_from_internal_args(
            lend(args),
            &mut policy,
            error.as_mut_ptr().cast(),
            error.len(),
        )
    };
    if valid {
        Ok(policy)
    } else {
        Err(c_string(&error[..]))
    }
}

impl Policy {
    pub(super) fn limits_workers(&self) -> bool {
        // SAFETY: C filled the policy.
        unsafe { cbm_index_policy_worker_enabled(self) }
    }

    fn members(&self) -> Option<Vec<(String, String)>> {
        // SAFETY: C filled the policy, its keys are static strings, and it
        // writes a terminated value within the capacity.
        unsafe {
            (0..cbm_index_policy_key_count())
                .map(|index| {
                    let key = cbm_index_policy_key_at(index);
                    let value = read_text(64, |out, capacity| {
                        cbm_index_policy_format(self, key, out, capacity)
                    })?;
                    Some((
                        borrow(key)?.to_str().ok()?.to_owned(),
                        value.into_string().ok()?,
                    ))
                })
                .collect()
        }
    }
}

pub(super) struct IndexSettings {
    pub(super) doc_candidates: Option<bool>,
    pub(super) policy: Vec<(String, String)>,
}

/// The settings an automatic index passes to its worker. `config` can be
/// null, which reads the saved settings.
pub(super) fn index_settings(config: *mut Config) -> Option<IndexSettings> {
    let mut policy = Policy::default();
    let mut error = [0u8; 256];
    let mut enabled = false;
    // SAFETY: `config` is null or the daemon's open store. A store opened
    // here is closed here. C fills the outputs within their capacities.
    let (loaded, doc_candidates) = unsafe {
        let owned = if config.is_null() {
            cbm_config_open(
                cache_dir().map_or(ptr::null(), |cache| cache.as_ptr()),
            )
        } else {
            ptr::null_mut()
        };
        let config = if config.is_null() { owned } else { config };
        let loaded = cbm_config_load_index_policy(
            config,
            &mut policy,
            error.as_mut_ptr().cast(),
            error.len(),
        );
        let is_set = loaded
            && cbm_config_get_bool_set(
                config,
                c"doc_candidates".as_ptr(),
                &mut enabled,
            );
        cbm_config_close(owned);
        (loaded, is_set.then_some(enabled))
    };
    if !loaded {
        log(
            Level::Error,
            c"daemon.index.policy",
            [(c"error", &c_string(&error[..]))],
        );
        return None;
    }
    Some(IndexSettings {
        doc_candidates,
        policy: policy.members()?,
    })
}

pub(super) fn outcome_name(outcome: c_int) -> &'static CStr {
    // SAFETY: C returns a static name for any value.
    unsafe { borrow(cbm_proc_outcome_str(outcome)) }.unwrap_or(c"unknown")
}

#[repr(C)]
pub(super) struct Thread {
    handle: libc::pthread_t,
}

impl Thread {
    /// # Safety
    /// `context` is what `entry` expects. It stays valid until the thread is
    /// joined, or `entry` owns it. `entry` still owns nothing on failure.
    pub(super) unsafe fn start(
        entry: ThreadEntry,
        context: *mut c_void,
    ) -> Option<Self> {
        // SAFETY: all-zero is a valid pthread_t to overwrite. The caller
        // vouches for the entry and its context.
        unsafe {
            let mut thread: Self = std::mem::zeroed();
            (cbm_thread_create(&mut thread, THREAD_STACK, entry, context) == 0)
                .then_some(thread)
        }
    }

    pub(super) fn join(mut self) {
        ffi_output::rows(std::slice::from_ref(&self.handle));
        // SAFETY: a started thread is joined once, because this takes it.
        unsafe { cbm_thread_join(&mut self) };
    }
}

/// Hand this thread's allocation counters over before it ends.
pub(super) fn flush_memory_counters() {
    // SAFETY: only touches counters of the calling thread.
    unsafe { cbm_mem_class_flush_thread() };
}

/// A held OS lock on one project.
pub(super) struct Lease(*mut LockLease);

pub(super) enum LeaseError {
    Busy,
    Failed,
}

impl Lease {
    /// Try once, or wait up to `wait_ms`.
    ///
    /// # Safety
    /// `manager` is a live lock manager.
    pub(super) unsafe fn acquire(
        manager: *mut LockManager,
        project: &CStr,
        wait_ms: Option<u32>,
    ) -> Result<Self, LeaseError> {
        let mut lease = ptr::null_mut();
        // SAFETY: the caller vouches for the manager. The registry stores an
        // owned lease, even with some failures.
        let status = unsafe {
            match wait_ms {
                Some(ms) => cbm_project_lock_acquire(
                    manager,
                    lend(project),
                    deadline_after(ms),
                    ptr::null(),
                    &mut lease,
                ),
                None => cbm_project_lock_try_acquire(
                    manager,
                    lend(project),
                    &mut lease,
                ),
            }
        };
        let lease = Self(lease);
        if status == LOCK_OK && !lease.0.is_null() {
            return Ok(lease);
        }
        lease.release();
        Err(if status == LOCK_BUSY {
            LeaseError::Busy
        } else {
            LeaseError::Failed
        })
    }

    /// Release the lock for certain, or end the process.
    pub(super) fn release(mut self) {
        let deadline = deadline_after(COORDINATION_CLEANUP_MS);
        while !self.0.is_null() {
            // SAFETY: the registry clears the pointer once it is released.
            unsafe { cbm_project_lock_lease_release(&mut self.0) };
            if self.0.is_null() {
                return;
            }
            if now_ms() >= deadline {
                force_terminate(c"project_lock_cleanup");
            }
            sleep_ms(1);
        }
    }
}

/// A graph opened for reading without waiting for a writer.
pub(super) struct Snapshot {
    store: *mut Store,
    scope: *mut StoreScope,
}

pub(super) enum SnapshotError {
    /// The database is readable and holds no graph.
    NoGraph,
    Unreadable,
}

impl Snapshot {
    pub(super) fn open(path: &CStr) -> Result<Self, SnapshotError> {
        let mut scope = ptr::null_mut();
        // SAFETY: C accepts a null store here and in close. A scope belongs
        // to the store that stays open with it.
        unsafe {
            let store = cbm_store_open_path_query_nowait(lend(path));
            let readable = cbm_cross_repo_open_graph_snapshot(store, &mut scope);
            if readable && !scope.is_null() {
                return Ok(Self { store, scope });
            }
            if !scope.is_null() {
                cbm_store_read_scope_close(scope);
            }
            cbm_store_close(store);
            Err(if readable {
                SnapshotError::NoGraph
            } else {
                SnapshotError::Unreadable
            })
        }
    }

    pub(super) fn reverse_pending(&self, project: &CStr) -> Option<bool> {
        let mut pending = false;
        // SAFETY: the store is open and the output is live.
        unsafe {
            cbm_cross_repo_read_reverse_pending(
                self.store,
                lend(project),
                &mut pending,
            )
        }
        .then_some(pending)
    }

    /// Whether an input moved during the run that wrote this graph.
    pub(super) fn inputs_moved(&self, project: &CStr) -> bool {
        // SAFETY: the store is open.
        unsafe { cbm_store_inputs_moved(self.store, lend(project)) }
    }

    pub(super) fn generation(&self) -> Option<CString> {
        // SAFETY: the store is open and C writes within the capacity.
        read_text(GENERATION_CAP, |out, capacity| unsafe {
            cbm_store_generation(self.store, out, capacity) == STORE_OK
        })
    }

    /// `Ok(None)` when the key is not set.
    pub(super) fn meta(&self, key: &CStr) -> Result<Option<Vec<u8>>, ()> {
        let mut value = ptr::null_mut();
        // SAFETY: the store is open. C returns a string of the store's
        // memory class, which is copied and freed here.
        unsafe {
            let status = cbm_store_meta_get(self.store, lend(key), &mut value);
            let copy = borrow(value).map(|text| text.to_bytes().to_vec());
            cbm_free(MEM_CLASS_STORE, value.cast());
            match status {
                STORE_OK => copy.map(Some).ok_or(()),
                STORE_NOT_FOUND => Ok(None),
                _ => Err(()),
            }
        }
    }

    /// Close the snapshot. False when its reads were not consistent.
    pub(super) fn close(self) -> bool {
        // SAFETY: self owns the scope and its store, closed in that order.
        unsafe {
            let consistent = cbm_store_read_scope_close(self.scope) == STORE_OK;
            cbm_store_close(self.store);
            consistent
        }
    }
}

/// The published generation of a project's graph, if it can be read now.
pub(super) fn read_generation(project: &CStr) -> Option<CString> {
    // SAFETY: C reads the live name and writes within the capacity.
    read_text(GENERATION_CAP, |out, capacity| unsafe {
        cbm_cross_repo_read_generation(lend(project), out, capacity)
    })
}

/// Whether the database at `path` holds this project with this root.
pub(super) fn stored_root_matches(
    path: &CStr,
    project: &CStr,
    root: &CStr,
) -> bool {
    let mut stored = StoredProject {
        name: ptr::null(),
        indexed_at: ptr::null(),
        root_path: ptr::null(),
    };
    // SAFETY: C fills owned fields, freed after the comparison. Closing a
    // null store does nothing.
    unsafe {
        let store = cbm_store_open_path_query_nowait(lend(path));
        let matches = !store.is_null()
            && cbm_store_get_project(store, lend(project), &mut stored)
                == STORE_OK
            && borrow(stored.root_path) == Some(root);
        cbm_project_free_fields(&mut stored);
        cbm_store_close(store);
        matches
    }
}

/// `cbm_daemon_application_worker_ops_t`: how a job runs its worker process.
/// Tests supply their own.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct WorkerOps {
    pub(super) context: *mut c_void,
    pub(super) start: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            usize,
            *const c_char,
            *const c_char,
            u64,
            *mut *mut c_void,
        ) -> c_int,
    >,
    pub(super) poll: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut *const WorkerResult,
        ) -> c_int,
    >,
    pub(super) cancel:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>,
    pub(super) log_path:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char>,
    pub(super) destroy: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
}

struct SupervisedWorker {
    handle: *mut WorkerHandle,
    project: Option<CString>,
}

impl WorkerOps {
    /// Workers under the index supervisor.
    pub(super) const SUPERVISED: Self = Self {
        context: ptr::null_mut(),
        start: Some(start_supervised),
        poll: Some(poll_supervised),
        cancel: Some(cancel_supervised),
        log_path: Some(supervised_log_path),
        destroy: Some(destroy_supervised),
    };
}

/// Pass worker warnings and errors on to the daemon log. Progress stays in
/// the worker's own log.
unsafe extern "C" fn relay_diagnostic(
    line: *const c_char,
    context: *mut c_void,
) {
    // SAFETY: the supervisor lends one line and the worker it belongs to.
    let (line, worker) =
        unsafe { (borrow(line), context.cast::<SupervisedWorker>().as_ref()) };
    let (Some(line), Some(worker)) = (line, worker) else {
        return;
    };
    let bytes = line.to_bytes();
    let names = |text: &[u8], json: &[u8]| {
        bytes.starts_with(text) || bytes.windows(json.len()).any(|w| w == json)
    };
    let level = if names(b"level=error ", b"\"level\":\"error\"") {
        Level::Error
    } else if names(b"level=warn ", b"\"level\":\"warn\"") {
        Level::Warn
    } else {
        return;
    };
    let project = worker.project.as_deref().unwrap_or_default();
    log(
        level,
        c"index.worker",
        [(c"project", project), (c"record", line)],
    );
}

unsafe extern "C" fn start_supervised(
    _: *mut c_void,
    args: *const c_char,
    memory_budget: usize,
    marker: *const c_char,
    quarantine: *const c_char,
    duration_origin_ms: u64,
    worker_out: *mut *mut c_void,
) -> c_int {
    // SAFETY: the job thread lends its arguments and the output. The worker
    // allocation stays in place until destroy, as the log callback needs.
    unsafe {
        worker_out.write(ptr::null_mut());
        let Some(args) = borrow(args) else { return -1 };
        let policy = match policy_from_args(args) {
            Ok(policy) => policy,
            Err(error) => {
                log(Level::Error, c"daemon.index.policy", [(c"error", &error)]);
                return -1;
            }
        };
        let root = string_arg(args.to_bytes(), "repo_path").map(c_string);
        let worker = Box::into_raw(Box::new(SupervisedWorker {
            handle: ptr::null_mut(),
            project: project_key(root.as_deref(), args),
        }));
        let result = cbm_index_worker_start_with_policy_log(
            args.as_ptr(),
            memory_budget,
            &policy,
            false,
            marker,
            quarantine,
            relay_diagnostic,
            worker.cast(),
            duration_origin_ms,
            &raw mut (*worker).handle,
        );
        if result == 0 {
            worker_out.write(worker.cast());
        } else {
            destroy_supervised(ptr::null_mut(), worker.cast());
        }
        result
    }
}

unsafe extern "C" fn poll_supervised(
    _: *mut c_void,
    worker: *mut c_void,
    result: *mut *const WorkerResult,
) -> c_int {
    // SAFETY: `worker` came from start and was not destroyed.
    unsafe {
        let handle = (*worker.cast::<SupervisedWorker>()).handle;
        cbm_index_worker_poll(handle, result)
    }
}

unsafe extern "C" fn cancel_supervised(
    _: *mut c_void,
    worker: *mut c_void,
) -> bool {
    // SAFETY: `worker` came from start and was not destroyed.
    unsafe {
        cbm_index_worker_request_cancel(
            (*worker.cast::<SupervisedWorker>()).handle,
        )
    }
}

unsafe extern "C" fn supervised_log_path(
    _: *mut c_void,
    worker: *mut c_void,
) -> *const c_char {
    // SAFETY: `worker` came from start and was not destroyed.
    unsafe {
        cbm_index_worker_log_path((*worker.cast::<SupervisedWorker>()).handle)
    }
}

unsafe extern "C" fn destroy_supervised(_: *mut c_void, worker: *mut c_void) {
    // SAFETY: `worker` came from start, and nothing uses it after this.
    unsafe {
        let worker = Box::from_raw(worker.cast::<SupervisedWorker>());
        cbm_index_worker_destroy(worker.handle);
    }
}
