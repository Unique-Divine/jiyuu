//! Providers are installed before dispatch and borrowed for the session.
use super::*;
type Executor = unsafe extern "C" fn(Handle, Text, Text, bool) -> Output;
type Status = unsafe extern "C" fn(Handle, Text) -> Output;
type Owner = unsafe extern "C" fn(Handle, Text, *mut Output) -> bool;
type Watch = unsafe extern "C" fn(Handle, Text, *mut WatchStatus);
type Provider<T> = (Option<T>, Handle);

#[derive(Default)]
pub(super) struct Hooks {
    pub(super) config: Handle,
    watcher: Handle,
    watch: Provider<Watch>,
    executor: Provider<Executor>,
    status: Provider<Status>,
    owner: Provider<Owner>,
    begin: Provider<Check>,
    pub(super) try_begin: Option<Check>,
    end: Option<Notify>,
    pub(super) quarantine: Provider<Check>,
    command: Provider<Check>,
    search: Overrides,
    #[cfg(feature = "native-engine-test-seams")]
    snapshot: Provider<Check>,
    #[cfg(feature = "native-engine-test-seams")]
    snippet: Provider<Notify>,
    #[cfg(feature = "native-engine-test-seams")]
    scan: Provider<Notify>,
}
macro_rules! provider {
    ($name:ident,$field:ident,$ty:ty) => {
        #[unsafe(no_mangle)]
        pub(crate) extern "C" fn $name(
            server: Option<&mut Server>,
            callback: Option<$ty>,
            context: Handle,
        ) {
            if let Some(s) = server {
                s.hooks.$field = (callback, context);
            }
        }
    };
}
provider!(cbm_mcp_server_set_watch_status_provider, watch, Watch);
provider!(cbm_mcp_server_set_index_executor, executor, Executor);
provider!(cbm_mcp_server_set_index_status_provider, status, Status);
provider!(cbm_mcp_server_set_index_named_owner, owner, Owner);
provider!(cbm_mcp_server_set_quarantine_test_hook, quarantine, Check);
provider!(cbm_mcp_server_set_command_test_hook, command, Check);
#[cfg(feature = "native-engine-test-seams")]
provider!(cbm_mcp_server_set_snapshot_read_test_hook, snapshot, Check);
#[cfg(feature = "native-engine-test-seams")]
provider!(
    cbm_mcp_server_set_snippet_capture_test_hook,
    snippet,
    Notify
);
#[cfg(feature = "native-engine-test-seams")]
provider!(cbm_mcp_server_set_project_scan_test_hook, scan, Notify);

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_set_project_mutation_guard(
    server: Option<&mut Server>,
    begin: Option<Check>,
    end: Option<Notify>,
    context: Handle,
) {
    if let Some(s) = server
        && begin.is_some() == end.is_some()
    {
        s.hooks.begin =
            (begin, if begin.is_some() { context } else { null_mut() });
        s.hooks.end = end;
        s.hooks.try_begin = None;
    }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_set_project_mutation_try_guard(
    server: Option<&mut Server>,
    try_begin: Option<Check>,
) {
    if let Some(s) = server
        && s.hooks.begin.0.is_some()
    {
        s.hooks.try_begin = try_begin;
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_project_mutation_begin(
    s: &Server,
    project: Text,
) -> bool {
    let (callback, context) = s.hooks.begin;
    // SAFETY: The provider borrows the project and its registered context.
    callback.is_none_or(|f| unsafe { f(context, project) })
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_project_mutation_try_begin(
    s: &Server,
    project: Text,
) -> bool {
    let (begin, context) = s.hooks.begin;
    // SAFETY: The try guard shares the blocking guard's context.
    begin.is_none()
        || s.hooks
            .try_begin
            .is_some_and(|f| unsafe { f(context, project) })
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_project_mutation_end(
    s: &Server,
    project: Text,
) {
    if let Some(f) = s.hooks.end {
        // SAFETY: The end callback shares the begin context.
        unsafe {
            f(s.hooks.begin.1, project);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_command_allowed(s: &Server, command: Text) -> bool {
    let (callback, context) = s.hooks.command;
    // SAFETY: This registered hook borrows the command during dispatch.
    callback.is_none_or(|f| unsafe { f(context, command) })
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_project_scan_should_stop(
    server: Option<&Server>,
    _db: Text,
) -> bool {
    #[cfg(feature = "native-engine-test-seams")]
    if let Some((Some(f), context)) = server.map(|s| s.hooks.scan) {
        // SAFETY: Test hooks borrow the current file through the call.
        unsafe {
            f(context, _db);
        }
    }
    cbm_mcp_request_cancelled(server)
}
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_run_snapshot_read_test_hook(
    s: &Server,
    path: Text,
) -> bool {
    let (callback, context) = s.hooks.snapshot;
    // SAFETY: The path lives through the test callback.
    callback.is_none_or(|f| unsafe { f(context, path) })
}
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_run_snippet_capture_test_hook(
    s: &Server,
    path: Text,
) {
    if let (Some(f), context) = s.hooks.snippet {
        // SAFETY: The path lives through the test callback.
        unsafe {
            f(context, path);
        }
    }
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Overrides {
    output_limit: usize,
    timeout_ms: u64,
    command: Text,
    scratch: Text,
    timeout_set: bool,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct WatchStatus {
    pub(crate) watched: bool,
    pub(crate) reason: Text,
    pub(crate) strategy: Text,
    pub(crate) poll_interval_ms: i32,
    pub(crate) last_scan_unix_s: i64,
    pub(crate) index_failures: i32,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_watcher_unwatch(watcher: Handle, project: Text);
    fn cbm_mcp_result_from_json(args: Text, payload: Text) -> Output;
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_set_config(
    server: Option<&mut Server>,
    config: Handle,
) {
    if let Some(s) = server {
        s.hooks.config = config;
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_set_watcher(
    server: Option<&mut Server>,
    watcher: Handle,
) {
    if let Some(s) = server {
        s.hooks.watcher = watcher;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_unwatch_project(s: &Server, project: Text) {
    if !s.hooks.watcher.is_null() {
        // SAFETY: The server borrows its watcher through dispatch.
        unsafe {
            cbm_watcher_unwatch(s.hooks.watcher, project);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_read_watch_status(
    s: &Server,
    project: Text,
    out: *mut WatchStatus,
) {
    // SAFETY: The caller provides writable storage and a project for this callback.
    unsafe {
        out.write(WatchStatus::default());
        if let (Some(f), context) = s.hooks.watch {
            f(context, project, out);
        } else {
            (*out).reason = c_str(c"no_watcher");
        }
        written(out, 1);
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_set_search_output_limit_for_test(
    server: Option<&mut Server>,
    limit: usize,
) {
    if let Some(s) = server {
        s.hooks.search.output_limit = limit;
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_set_search_scan_command_for_test(
    server: Option<&mut Server>,
    command: Text,
) {
    if let Some(s) = server {
        s.hooks.search.command = command;
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_set_search_scratch_dir_for_test(
    server: Option<&mut Server>,
    dir: Text,
) {
    if let Some(s) = server {
        s.hooks.search.scratch = dir;
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_set_search_scan_timeout_for_test(
    server: Option<&mut Server>,
    timeout: u64,
    set: bool,
) {
    if let Some(s) = server {
        s.hooks.search.timeout_ms = timeout;
        s.hooks.search.timeout_set = set;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_read_search_overrides(
    s: &Server,
    out: *mut Overrides,
) {
    let mut value = s.hooks.search;
    // SAFETY: The default directory is process-owned. The output has one slot.
    unsafe {
        if value.scratch.is_null() {
            #[cfg(not(windows))]
            {
                value.scratch = c_str(c"/tmp");
            }
            #[cfg(windows)]
            {
                value.scratch = [c"TEMP", c"TMP"]
                    .into_iter()
                    .map(|key| libc::getenv(c_str(key)).cast_const())
                    .find(|p| !p.is_null())
                    .unwrap_or_else(|| c_str(c"."));
            }
        }
        crate::ffi_output::write(out, value);
    }
}

use crate::index_repository::native::NativeHost;
impl Server {
    pub(crate) fn host(&self) -> NativeHost {
        let context = self.context.borrow();
        NativeHost {
            session_root: c_str(&context.root),
            allowed_root: ptr(context.allowed.as_deref()),
            config: self.hooks.config,
            executor: self.hooks.executor.0,
            executor_context: self.hooks.executor.1,
            status: self.hooks.status.0,
            status_context: self.hooks.status.1,
            named_owner: self.hooks.owner.0,
            named_owner_context: self.hooks.owner.1,
            log: None,
            log_context: null_mut(),
            cancelled: self.scope.flag.as_ptr().cast(),
            has_policy: context.policy,
        }
    }
}

type Override =
    unsafe extern "C" fn(Text, *const c_void, Handle, Text) -> Output;
type Release = unsafe extern "C" fn(Output);
static READ: Mutex<Option<(Override, Release)>> = Mutex::new(None);
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_set_read_override(
    callback: Option<Override>,
    release: Option<Release>,
) {
    *READ.lock().unwrap_or_else(|e| e.into_inner()) = callback.zip(release);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_try_read_override(
    tool: Text,
    args: Text,
    options: *const c_void,
    store: Handle,
    project: Text,
) -> Output {
    let Some((callback, release)) =
        *READ.lock().unwrap_or_else(|e| e.into_inner())
    else {
        return null_mut();
    };
    // SAFETY: The registered reader borrows the arguments and supplies its own release function.
    unsafe {
        let value = callback(tool, options, store, project);
        if value.is_null() {
            return null_mut();
        }
        let result = cbm_mcp_result_from_json(args, value);
        release(value);
        result
    }
}
