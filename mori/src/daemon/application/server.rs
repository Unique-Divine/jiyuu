//! The application itself: its settings, its lock, and its lifetime.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::mutations;
use super::native::*;
use super::sessions;
use super::state::{self, JobId, SessionId};
use super::wire::DIGEST_LEN;

pub(super) const POLL_MS: u64 = 10;
const DEFAULT_JOB_LIMIT: usize = 4;
const DEFAULT_FREE_TIMEOUT_MS: u32 = 3000;
const BACKGROUND_REAP_MS: u32 = 10_000;

/// What the runtime holds as a session, and the context of its MCP callbacks.
pub(super) struct SessionHandle {
    pub(super) app: *const App,
    pub(super) id: SessionId,
    pub(super) mcp: *mut McpServer,
    /// The current request came on the one-shot tool channel, whose client
    /// closes right after the reply. Only that request's thread uses it.
    pub(super) one_shot: AtomicBool,
}

impl SessionHandle {
    pub(super) fn app(&self) -> &App {
        // SAFETY: the application outlives its sessions.
        unsafe { &*self.app }
    }

    /// The session's root as the MCP server holds it, when it has one.
    pub(super) fn root(&self) -> Option<&CStr> {
        // SAFETY: the server is live. It sets its context once, before any
        // work reads it, and keeps the strings until it is freed.
        unsafe { borrow(cbm_mcp_server_session_root(self.mcp.as_ref())) }
            .filter(|root| !root.is_empty())
    }

    pub(super) fn project(&self) -> Option<&CStr> {
        // SAFETY: as for `root`.
        unsafe { borrow(cbm_mcp_server_session_project(self.mcp.as_ref())) }
            .filter(|project| !project.is_empty())
    }

    pub(super) fn root_allowed(
        &self,
        root: &CStr,
    ) -> Result<(), std::ffi::CString> {
        // SAFETY: as for `root`.
        root_allowed(root, unsafe {
            cbm_mcp_server_allowed_root(self.mcp.as_ref())
        })
    }

    /// Whether the daemon may work on the session's own root by itself.
    pub(super) fn workspace_allowed(&self, operation: &CStr) -> bool {
        let checked = match self.root() {
            Some(root) => self.root_allowed(root),
            None => Err(c"session root is unavailable".into()),
        };
        if let Err(reason) = &checked {
            log(
                Level::Warn,
                c"daemon.workspace.skipped",
                [(c"operation", operation), (c"detail", reason)],
            );
        }
        checked.is_ok()
    }
}

/// A session in the list. Closing takes it out before its handle is freed.
#[derive(Clone, Copy)]
pub(super) struct SessionRef(*const SessionHandle);

impl SessionRef {
    pub(super) fn new(handle: *const SessionHandle) -> Self {
        Self(handle)
    }

    /// The handle outlives the critical section that found it in the list.
    pub(super) fn get<'a>(self) -> &'a SessionHandle {
        // SAFETY: a listed session is live, and every caller holds the mutex
        // or runs a request of this session.
        unsafe { &*self.0 }
    }
}

pub(super) type State = state::State<SessionRef, Thread, Lease>;

/// `cbm_daemon_application_t`.
pub(super) struct App {
    state: Mutex<State>,
    /// Written with the mutex held. C polls it as an `atomic_int` while it
    /// repairs links.
    stopping: AtomicI32,
    pub(super) watcher: *mut Watcher,
    pub(super) config: *mut Config,
    pub(super) project_locks: *mut LockManager,
    pub(super) worker_ops: WorkerOps,
    /// Only report what a repair would do.
    pub(super) observe_repair: bool,
    pub(super) repair_enabled: bool,
    pub(super) readiness_secret: Option<[u8; DIGEST_LEN]>,
}

impl App {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst) != 0
    }

    /// The caller holds the mutex.
    pub(super) fn stop(&self) {
        self.stopping.store(1, Ordering::SeqCst);
    }

    pub(super) fn stopping_flag(&self) -> *const c_int {
        self.stopping.as_ptr()
    }

    /// Join and drop the jobs that nothing waits for any more.
    pub(super) fn reap_jobs(&self) {
        loop {
            let job = self.lock().take_finished_job();
            let Some(job) = job else { return };
            if let Some(thread) = job.thread {
                thread.join();
            }
        }
    }

    /// Wait until a cancelled automatic job is contained, then release the
    /// last subscription. A successful job has already contained its worker,
    /// though its thread can still repair links.
    pub(super) fn cancel_join(&self, job: Option<JobId>) {
        let Some(id) = job else { return };
        let deadline = deadline_after(BACKGROUND_REAP_MS);
        loop {
            let mut state = self.lock();
            let contained = state.job(id).is_none_or(|job| {
                job.terminal && (job.thread_done || job.successful)
            });
            if contained {
                state.unsubscribe(id);
            }
            drop(state);
            if contained {
                self.reap_jobs();
                return;
            }
            if now_ms() >= deadline {
                force_terminate(c"auto_index_cleanup");
            }
            sleep_ms(POLL_MS);
        }
    }

    /// Cancel everything and wait for it to end.
    fn shutdown(&self, timeout_ms: u32) -> bool {
        let deadline = deadline_after(timeout_ms);
        let mut state = self.lock();
        self.stop();
        let sessions: Vec<_> =
            state.sessions.iter().map(|session| session.id).collect();
        for id in sessions {
            let Some(session) = state.session(id) else {
                continue;
            };
            let job = session.auto_index_job.take();
            // SAFETY: a listed session's server is live.
            unsafe {
                cbm_mcp_server_cancel_active(session.handle.get().mcp.as_ref())
            };
            if let Some(job) = job {
                state.unsubscribe(job);
            }
        }
        state.cancel_jobs();
        drop(state);
        loop {
            if self.lock().quiescent() {
                self.reap_jobs();
                return true;
            }
            if now_ms() >= deadline {
                return false;
            }
            sleep_ms(POLL_MS);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(secret) = &mut self.readiness_secret {
            // SAFETY: clears exactly the secret.
            unsafe {
                cbm_secure_zero(secret.as_mut_ptr().cast(), secret.len());
            }
        }
    }
}

/// `cbm_daemon_application_config_t`.
#[repr(C)]
struct AppConfig {
    watcher: *mut Watcher,
    config: *mut Config,
    worker_ops: *const WorkerOps,
    physical_job_limit: usize,
    memory_budget: usize,
    project_locks: *mut LockManager,
    readiness_secret: *const u8,
    readiness_secret_length: usize,
}

/// `cbm_daemon_runtime_application_callbacks_t`.
#[repr(C)]
pub(super) struct Callbacks {
    context: *mut c_void,
    session_open: Option<
        unsafe extern "C" fn(*mut c_void, u64, u64) -> *mut SessionHandle,
    >,
    request: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut SessionHandle,
            u64,
            *const u8,
            u32,
            *mut *mut u8,
            *mut u32,
        ) -> c_int,
    >,
    request_cancel:
        Option<unsafe extern "C" fn(*mut c_void, *mut SessionHandle, u64)>,
    session_cancel:
        Option<unsafe extern "C" fn(*mut c_void, *mut SessionHandle)>,
    session_close: Option<unsafe extern "C" fn(*mut c_void, *mut SessionHandle)>,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_new(
    config: *const AppConfig,
) -> *mut App {
    // SAFETY: C lends null or a complete config, whose secret has the stated
    // length. What the config borrows lives as long as the application.
    unsafe {
        let config = config.as_ref();
        let mut readiness_secret = None;
        if let Some(config) = config
            && !(config.readiness_secret.is_null()
                && config.readiness_secret_length == 0)
        {
            if config.readiness_secret.is_null()
                || config.readiness_secret_length != DIGEST_LEN
            {
                return ptr::null_mut();
            }
            readiness_secret = Some(*config.readiness_secret.cast());
        }
        let worker_ops = config
            .and_then(|config| config.worker_ops.as_ref())
            .filter(|ops| ops.start.is_some())
            .copied()
            .unwrap_or(WorkerOps::SUPERVISED);
        if worker_ops.poll.is_none()
            || worker_ops.cancel.is_none()
            || worker_ops.log_path.is_none()
            || worker_ops.destroy.is_none()
        {
            return ptr::null_mut();
        }
        let budget = config
            .map(|config| config.memory_budget)
            .filter(|&budget| budget > 0)
            .unwrap_or_else(|| cbm_mem_budget());
        let mut job_limit = config
            .map(|config| config.physical_job_limit)
            .filter(|&limit| limit > 0)
            .unwrap_or(DEFAULT_JOB_LIMIT);
        if budget > 0 {
            // Every admitted worker gets at least one byte.
            job_limit = job_limit.min(budget);
        }
        let enabled =
            |name| env(name).is_some_and(|value| value.as_c_str() == c"1");
        let observe_repair = enabled(c"MORI_OBSERVE_PROVIDER_REPAIR");
        let app = Box::into_raw(Box::new(App {
            state: Mutex::new(State::new(job_limit, budget)),
            stopping: AtomicI32::new(0),
            watcher: config.map_or(ptr::null_mut(), |config| config.watcher),
            config: config.map_or(ptr::null_mut(), |config| config.config),
            project_locks: config
                .map_or(ptr::null_mut(), |config| config.project_locks),
            worker_ops,
            observe_repair,
            // Observation stays read-only even when both are set.
            repair_enabled: !observe_repair && enabled(c"MORI_PROVIDER_REPAIR"),
            readiness_secret,
        }));
        if !(*app).watcher.is_null() {
            cbm_watcher_set_project_mutation_guard(
                (*app).watcher,
                Some(mutations::watcher_begin),
                Some(mutations::watcher_end),
                Some(mutations::watcher_pruned),
                app.cast(),
            );
        }
        app
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_runtime_callbacks(
    app: *mut App,
) -> Callbacks {
    let live = !app.is_null();
    Callbacks {
        context: app.cast(),
        session_open: live.then_some(sessions::open as _),
        request: live.then_some(sessions::request as _),
        request_cancel: live.then_some(sessions::request_cancel as _),
        session_cancel: live.then_some(sessions::cancel as _),
        session_close: live.then_some(sessions::close as _),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_set_permanent(
    app: *const App,
    permanent: bool,
) {
    // SAFETY: C lends null or its live application.
    let Some(app) = (unsafe { app.as_ref() }) else {
        return;
    };
    app.lock().permanent = permanent;
    if permanent {
        app.request_recovery();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_shutdown(
    app: *const App,
    timeout_ms: u32,
) -> bool {
    // SAFETY: C lends null or its live application.
    unsafe { app.as_ref() }.is_some_and(|app| app.shutdown(timeout_ms))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_free_with_timeout(
    app: *mut App,
    timeout_ms: u32,
) -> bool {
    // SAFETY: C passes null or an application from `new`. It is freed once,
    // and only after nothing uses it any more.
    unsafe {
        let Some(live) = app.as_ref() else {
            return true;
        };
        if !live.shutdown(timeout_ms) {
            // The caller keeps the application and can try again.
            log(
                Level::Error,
                c"daemon.application.free_busy",
                [(c"action", c"retain")],
            );
            return false;
        }
        let recovery = live.lock().recovery.thread.take();
        if let Some(thread) = recovery {
            thread.join();
        }
        if !live.watcher.is_null() {
            // This waits for a prune callback that still uses the context.
            cbm_watcher_set_project_mutation_guard(
                live.watcher,
                None,
                None,
                None,
                ptr::null_mut(),
            );
        }
        let state = {
            let mut state = live.lock();
            std::mem::replace(&mut *state, State::new(0, 0))
        };
        for session in state.sessions {
            let handle = Box::from_raw(session.handle.0.cast_mut());
            cbm_mcp_server_free(handle.mcp);
        }
        for watch in state.watches {
            if !live.watcher.is_null() {
                cbm_watcher_unwatch(live.watcher, lend(&watch.project));
            }
        }
        for job in state.jobs {
            if let Some(thread) = job.thread {
                thread.join();
            }
        }
        drop(Box::from_raw(app));
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_free(app: *mut App) -> bool {
    // SAFETY: the same contract.
    unsafe {
        cbm_daemon_application_free_with_timeout(app, DEFAULT_FREE_TIMEOUT_MS)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_active_jobs(
    app: *const App,
) -> usize {
    // SAFETY: C lends null or its live application.
    unsafe { app.as_ref() }.map_or(0, |app| app.lock().active_jobs())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_job_subscribers(
    app: *const App,
    project: *const c_char,
) -> usize {
    // SAFETY: C lends null or its live application and a live name.
    let (app, project) = unsafe { (app.as_ref(), borrow(project)) };
    let (Some(app), Some(project)) = (app, project) else {
        return 0;
    };
    let state = app.lock();
    state
        .jobs
        .iter()
        .find(|job| *job.spec.project == *project)
        .map_or(0, |job| job.subscribers)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_physical_job_limit(
    app: *const App,
) -> usize {
    // SAFETY: C lends null or its live application.
    unsafe { app.as_ref() }.map_or(0, |app| app.lock().job_limit)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_worker_memory_budget_bytes(
    app: *const App,
) -> usize {
    // SAFETY: C lends null or its live application.
    unsafe {
        app.as_ref().map_or(0, |app| {
            app.lock().memory_slice(cbm_graph_mem_cached_bytes()).0
        })
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "session_test.rs"]
mod session_test;
