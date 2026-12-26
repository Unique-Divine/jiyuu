//! The dispatch thread owns the store, profile and request-local cells.
//! Automatic index retries read the published context and immutable hooks.
//! Cancellation touches only the synchronized request scope.
use crate::ffi_output::{c_str, written};
use crate::request::{Owned, optional};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::{
    Mutex, OnceLock,
    atomic::{
        AtomicI32,
        Ordering::{Acquire, Release},
    },
};

pub(crate) mod dispatch;
pub(crate) mod hooks;
mod repair;
pub(crate) mod session;
mod store;
type Text = *const c_char;
type Output = *mut c_char;
type Handle = *mut c_void;
type Check = unsafe extern "C" fn(Handle, Text) -> bool;
type Notify = unsafe extern "C" fn(Handle, Text);

#[derive(Default)]
struct Scope {
    depth: Mutex<u32>,
    flag: AtomicI32,
}
impl Scope {
    fn begin(&self) -> bool {
        let mut depth = self.depth.lock().unwrap_or_else(|e| e.into_inner());
        let Some(next) = depth.checked_add(1) else {
            return false;
        };
        if *depth == 0 {
            self.flag.store(0, Release);
        }
        *depth = next;
        true
    }
    fn end(&self) {
        let mut depth = self.depth.lock().unwrap_or_else(|e| e.into_inner());
        *depth = depth.saturating_sub(1);
        if *depth == 0 {
            self.flag.store(0, Release);
        }
    }
    fn cancel(&self) -> bool {
        let depth = self.depth.lock().unwrap_or_else(|e| e.into_inner());
        if *depth == 0 {
            return false;
        }
        self.flag.store(1, Release);
        true
    }
    fn cancelled(&self) -> bool {
        self.flag.load(Acquire) != 0
    }
}

#[derive(Default)]
pub(crate) struct Server {
    scope: Scope,
    store: Cell<Handle>,
    project: RefCell<Option<CString>>,
    last: Cell<i64>,
    corrupt: RefCell<Option<CString>>,
    context: OnceLock<session::Context>,
    hooks: hooks::Hooks,
    batch: Cell<bool>,
    profile: Cell<c_int>,
    jobs: Handle,
    active: Mutex<(i64, Option<CString>)>,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_open(path: Text) -> Handle;
    fn cbm_store_open_memory() -> Handle;
    fn cbm_store_close(store: Handle);
    fn cbm_store_db_path(store: Handle) -> Text;
    fn cbm_architecture_jobs_new() -> Handle;
    fn cbm_architecture_jobs_free(jobs: Handle);
    fn cbm_project_name_from_path(path: Text) -> Output;
    fn cbm_resolve_cache_dir() -> Text;
    fn cbm_log(level: i32, msg: Text, ...);
}
fn ptr(s: Option<&CStr>) -> Text {
    s.map_or(null(), c_str)
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
impl Server {
    fn close(&self) {
        let store = self.store.replace(null_mut());
        if !store.is_null() {
            // SAFETY: Each cached handle belongs to this server and closes once.
            unsafe {
                cbm_store_close(store);
            }
        }
        self.project.replace(None);
    }
    fn matches(&self, project: &CStr) -> bool {
        self.project.borrow().as_deref() == Some(project)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: Stop the session's projection worker before releasing its store.
        unsafe {
            cbm_architecture_jobs_free(self.jobs);
        }
        self.close();
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_server_new(path: Text) -> *mut Server {
    // SAFETY: A non-null path is terminated. Each constructor returns an owned handle.
    unsafe {
        let project = optional(path).map(CStr::to_owned);
        let store = if path.is_null() {
            cbm_store_open_memory()
        } else {
            cbm_store_open(path)
        };
        let mut server = Box::<Server>::default();
        server.store.set(store);
        server.project.replace(project);
        server.jobs = cbm_architecture_jobs_new();
        Box::into_raw(server)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_server_free(server: *mut Server) {
    if !server.is_null() {
        // SAFETY: The owner relinquishes the box after all calls have finished.
        unsafe {
            drop(Box::from_raw(server));
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_architecture_jobs(server: Option<&Server>) -> Handle {
    server.map_or(null_mut(), |s| s.jobs)
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_store(
    server: Option<&Server>,
) -> Handle {
    server.map_or(null_mut(), |s| s.store.get())
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_has_cached_store(server: Option<&Server>) -> bool {
    !cbm_mcp_server_store(server).is_null()
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_set_tool_profile(
    server: Option<&Server>,
    profile: i32,
) {
    if let Some(s) = server {
        s.profile.set(profile);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_server_set_project(
    server: Option<&Server>,
    project: Text,
) {
    if let Some(s) = server {
        // SAFETY: Copy the optional terminated name during this call.
        s.project
            .replace(unsafe { optional(project) }.map(CStr::to_owned));
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_server_evict_idle(server: Option<&Server>, timeout: i32) {
    if let Some(s) = server
        && !s.store.get().is_null()
        && s.last.get() != 0
        && now() - s.last.get() >= i64::from(timeout)
    {
        s.close();
        s.last.set(0);
    }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_release_pristine_memory_store(
    server: Option<&Server>,
) -> bool {
    let Some(s) = server else {
        return false;
    };
    // SAFETY: The live server owns its non-null store.
    if s.store.get().is_null()
        || s.project.borrow().is_some()
        || s.last.get() != 0
        || !unsafe { cbm_store_db_path(s.store.get()) }.is_null()
    {
        return false;
    }
    s.close();
    true
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_release_project_store(s: &Server, project: Text) {
    // SAFETY: The caller lends a project name.
    if unsafe { optional(project) }.is_some_and(|p| s.matches(p)) {
        s.close();
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_cancel_active(
    server: Option<&Server>,
) -> bool {
    server.is_some_and(|s| s.scope.cancel())
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_request_scope_begin(
    server: Option<&Server>,
) -> bool {
    server.is_some_and(|s| s.scope.begin())
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_request_scope_end(
    server: Option<&Server>,
) {
    if let Some(s) = server {
        s.scope.end();
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_request_cancelled(server: Option<&Server>) -> bool {
    server.is_some_and(|s| s.scope.cancelled())
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_read_request_cancelled(server: Option<&Server>) -> bool {
    cbm_mcp_request_cancelled(server)
}
