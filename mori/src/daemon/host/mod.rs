//! The daemon process: startup, the lifetime loop and teardown.

mod log;
#[cfg(feature = "native-engine-test-seams")]
mod test_seams;

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread::sleep;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::daemon_bootstrap::{
    BuildIdentity, COHORT_BUSY, COHORT_CONFLICT, COHORT_IO, COHORT_OK, Conflict,
    MESSAGE_SIZE, Native, cbm_daemon_conflict_format,
    cbm_version_cohort_acquire, cbm_version_cohort_lease_release,
    cbm_version_cohort_log_conflict, cbm_version_cohort_manager_free,
    cbm_version_cohort_manager_new, deadline_after, diagnostic, now_ms,
    record_current, released_in_time,
};
use crate::daemon_host_named_watch::{
    self as named_watch, NamedWatch, Snapshot,
};
use crate::ffi_output::{lend, lend_mut};
use crate::native_thread::NativeThread;
use crate::ui_http_host::{
    Config as UiConfig, Host as HttpHost, Ops as HttpOps,
};
use log::{ERROR, INFO, WARN, log};

const MAX_CLIENTS: u32 = 64;
const LEASE_TIMEOUT_MS: u64 = 30_000;
const REQUEST_TIMEOUT_MS: u32 = 5_000;
const RUNTIME_SHUTDOWN_MS: u32 = 10_000;
const APPLICATION_SHUTDOWN_MS: u32 = 10_000;
const INITIAL_CLIENT_TIMEOUT_MS: u32 = 10_000;
/// The previous daemon stops serving clients before it releases its claim, and
/// the next one can start in between. Wait for that release. Clients allow
/// 30 s for a daemon to start.
const CLAIM_TIMEOUT_MS: u32 = 12_000;
const TICK_MS: u32 = 100;
const WATCH_INTERVAL_MS: c_int = 5_000;
const NAMED_WATCH_POLL_MS: u64 = 1_000;
/// Cleaners of temporary files act on days without use. One minute keeps the
/// gap after a long sleep short (#2178).
const TOUCH_INTERVAL_MS: u64 = 60_000;
const CONFLICT_LOG_CAP: usize = 1024 * 1024;
const SECRET_SIZE: usize = 32;
const PATH_CAP: usize = 4096;

// cbm_daemon_runtime_service_state_t
const STOPPING: c_int = 3;
const EXITED: c_int = 4;

/// cbm_daemon_host_config_t
#[repr(C)]
struct HostConfig {
    endpoint: *const c_void,
    identity: BuildIdentity,
    executable_path: *const c_char,
    stop_requested: *const AtomicI32,
    permanent: bool,
}

/// cbm_daemon_runtime_application_callbacks_t. The runtime alone calls these.
#[repr(C)]
struct ApplicationCallbacks {
    context: Native,
    functions: [*const c_void; 5],
}

/// cbm_daemon_runtime_service_config_t
#[repr(C)]
struct ServiceConfig {
    endpoint: *const c_void,
    identity: BuildIdentity,
    conflict_log_path: *const c_char,
    conflict_log_cap_bytes: usize,
    max_clients: u32,
    lease_timeout_ms: u64,
    request_timeout_ms: u32,
    shutdown_timeout_ms: u32,
    application: ApplicationCallbacks,
    permanent: bool,
}

/// cbm_daemon_application_config_t
#[repr(C)]
struct ApplicationConfig {
    watcher: Native,
    config: Native,
    worker_ops: *const c_void,
    physical_job_limit: usize,
    aggregate_memory_budget_bytes: usize,
    project_locks: Native,
    ui_readiness_secret: *const u8,
    ui_readiness_secret_length: usize,
}

/// cbm_system_info_t
#[repr(C)]
struct SystemInfo {
    total_cores: c_int,
    perf_cores: c_int,
    total_ram: usize,
}

// Compiled only for 64-bit Unix. The headers assert the same sizes.
const _: () = {
    assert!(size_of::<HostConfig>() == 72);
    assert!(size_of::<ServiceConfig>() == 144);
    assert!(size_of::<ApplicationConfig>() == 64);
};

type IndexFn =
    unsafe extern "C" fn(Native, *const c_char, *const c_char) -> c_int;

unsafe extern "C" {
    fn cbm_safe_getenv(
        name: *const c_char,
        buffer: *mut c_char,
        size: usize,
        fallback: *const c_char,
    ) -> *const c_char;
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_hook_path_is_abs(path: *const c_char) -> bool;
    fn cbm_system_info() -> SystemInfo;
    fn cbm_mem_ram_fraction_for_total(total: usize) -> f64;
    fn cbm_mem_init(fraction: f64);
    fn cbm_mem_budget() -> usize;
    fn cbm_secure_random(buffer: *mut c_void, length: usize) -> bool;
    fn cbm_secure_zero(buffer: *mut c_void, length: usize);
    fn cbm_index_supervisor_mark_host();
    fn cbm_diag_start() -> bool;
    fn cbm_diag_stop();

    fn cbm_config_open(cache: *const c_char) -> Native;
    fn cbm_config_close(config: Native);
    fn cbm_config_get_bool(
        config: Native,
        key: *const c_char,
        default: bool,
    ) -> bool;
    fn cbm_config_watcher_enabled(config: Native) -> bool;
    fn cbm_config_watch_non_git(config: Native) -> bool;
    fn cbm_store_open_memory() -> Native;
    fn cbm_store_close(store: Native);
    fn cbm_watcher_new(
        store: Native,
        index: IndexCallback,
        context: Native,
    ) -> Native;
    fn cbm_watcher_free(watcher: Native);
    fn cbm_watcher_set_poll_non_git(watcher: Native, enabled: bool);
    fn cbm_watcher_run(watcher: Native, interval_ms: c_int) -> c_int;
    fn cbm_watcher_stop(watcher: Native);
    fn cbm_project_lock_manager_new(endpoint: *mut c_void) -> Native;
    fn cbm_project_lock_manager_free(manager: *mut Native) -> c_int;

    static CBM_EMBEDDED_FILE_COUNT: c_int;
    fn cbm_ui_config_load(config: *mut UiConfig);
    fn cbm_http_server_set_binary_path(path: *const c_char);
    fn cbm_http_server_new(port: c_int) -> Native;
    fn cbm_http_server_free(server: Native) -> bool;
    fn cbm_http_server_stop(server: Native);
    fn cbm_http_server_schedule_run(server: Native) -> bool;
    fn cbm_http_server_cancel_scheduled_run(server: Native) -> bool;
    fn cbm_http_server_run(server: Native);
    fn cbm_http_server_set_watcher(server: Native, watcher: Native);
    fn cbm_http_server_set_index_executor(
        server: Native,
        executor: IndexFn,
        context: Native,
    );
    fn cbm_http_server_set_project_mutation_guard(
        server: Native,
        begin: unsafe extern "C" fn(Native, *const c_char) -> bool,
        end: unsafe extern "C" fn(Native, *const c_char),
        context: Native,
    );
    fn cbm_http_server_set_readiness_secret(server: Native, secret: *const u8);

    fn cbm_daemon_application_new(config: *const ApplicationConfig) -> Native;
    fn cbm_daemon_application_set_permanent(
        application: Native,
        permanent: bool,
    );
    fn cbm_daemon_application_reconcile_named_watches(
        application: Native,
        entries: *mut NamedWatch,
        count: usize,
        pending: *mut bool,
    ) -> bool;
    fn cbm_daemon_application_named_watches_match(
        application: Native,
        entries: *const NamedWatch,
        count: usize,
    ) -> bool;
    fn cbm_daemon_application_shutdown(
        application: Native,
        timeout_ms: u32,
    ) -> bool;
    fn cbm_daemon_application_free(application: Native) -> bool;
    fn cbm_daemon_application_runtime_callbacks(
        application: Native,
    ) -> ApplicationCallbacks;
    fn cbm_daemon_application_watcher_index(
        project: *const c_char,
        root: *const c_char,
        application: Native,
    ) -> c_int;
    fn cbm_daemon_application_index(
        application: Native,
        project: *const c_char,
        root: *const c_char,
    ) -> c_int;
    fn cbm_daemon_application_project_mutation_try_begin(
        application: Native,
        project: *const c_char,
    ) -> bool;
    fn cbm_daemon_application_project_mutation_end(
        application: Native,
        project: *const c_char,
    );
    fn cbm_daemon_application_physical_job_limit(application: Native) -> usize;
    fn cbm_daemon_application_worker_memory_budget_bytes(
        application: Native,
    ) -> usize;

    fn cbm_version_cohort_lease_touch(lease: Native) -> c_int;
    fn cbm_version_cohort_daemon_claim_acquire(
        manager: Native,
        claim: *mut Native,
    ) -> c_int;
    fn cbm_version_cohort_daemon_claim_release(claim: *mut Native) -> c_int;
    fn cbm_version_cohort_daemon_claim_touch(claim: Native) -> c_int;
    fn cbm_daemon_ipc_participant_guard_try_join(
        endpoint: *const c_void,
        guard: *mut Native,
    ) -> c_int;
    fn cbm_daemon_ipc_participant_guard_release(guard: *mut Native) -> bool;
    fn cbm_daemon_ipc_participant_guard_touch(
        endpoint: *const c_void,
        guard: Native,
    ) -> c_int;
    fn cbm_daemon_ipc_lifetime_reservation_try_acquire(
        endpoint: *const c_void,
        reservation: *mut Native,
    ) -> c_int;
    fn cbm_daemon_ipc_lifetime_reservation_release(reservation: Native);

    fn cbm_daemon_runtime_service_start_reserved(
        config: *const ServiceConfig,
        reservation: *mut Native,
    ) -> Native;
    fn cbm_daemon_runtime_service_state(service: Native) -> c_int;
    fn cbm_daemon_runtime_service_clients_admitted_total(service: Native)
    -> u64;
    fn cbm_daemon_runtime_service_reconcile_lifetime(service: Native);
    fn cbm_daemon_runtime_service_touch_listener(service: Native) -> c_int;
    fn cbm_daemon_runtime_service_wait_exited(
        service: Native,
        timeout_ms: u32,
    ) -> bool;
    fn cbm_daemon_runtime_service_stop(service: Native, timeout_ms: u32)
    -> bool;
    fn cbm_daemon_runtime_service_free(service: Native) -> bool;
}

type IndexCallback =
    unsafe extern "C" fn(*const c_char, *const c_char, Native) -> c_int;

fn log_component(level: c_int, message: &CStr, component: &CStr) {
    log(level, message, &[(c"component", component)]);
}

/// Exit without teardown. A callback thread may still use what teardown would
/// free. The system releases the native locks, and supervised workers see
/// that their parent is gone.
fn force_terminate(component: &CStr) -> ! {
    log_component(ERROR, c"daemon.forced_shutdown", component);
    unsafe { libc::_exit(libc::EXIT_FAILURE) }
}

/// Release a claim, or exit when that does not work in time.
fn release_or_exit(component: &CStr, release: impl FnMut() -> bool) {
    if !released_in_time(release) {
        // Startup can fail before the log is open, and teardown closes it.
        if !log::is_open() {
            log::open();
        }
        force_terminate(component);
    }
}

fn release_handle(
    handle: &mut Native,
    component: &CStr,
    release: impl Fn(&mut Native),
) {
    release_or_exit(component, || {
        if !handle.is_null() {
            lend_mut(handle);
            release(handle);
        }
        handle.is_null()
    });
}

/// What the watcher and UI threads borrow. Its address must not change while
/// they run. They only read it, and the daemon thread changes it only while
/// they are not running, apart from `http_thread`, which they never touch.
struct Services {
    application: Cell<Native>,
    watcher: Cell<Native>,
    http_thread: Cell<Option<NativeThread>>,
    readiness_secret: Cell<[u8; SECRET_SIZE]>,
}

impl Services {
    fn owner(&self) -> Native {
        (&raw const *self).cast_mut().cast()
    }
}

unsafe fn services<'a>(owner: Native) -> &'a Services {
    // SAFETY: Callbacks get the pointer from Services::owner, and their
    // threads are joined before State drops the box.
    unsafe { &*owner.cast::<Services>() }
}

unsafe fn application(owner: Native) -> Option<Native> {
    let application = unsafe { services(owner) }.application.get();
    (!application.is_null()).then_some(application)
}

unsafe extern "C" fn watcher_index(
    project: *const c_char,
    root: *const c_char,
    owner: Native,
) -> c_int {
    unsafe {
        application(owner).map_or(-1, |application| {
            cbm_daemon_application_watcher_index(project, root, application)
        })
    }
}

unsafe extern "C" fn ui_index(
    owner: Native,
    root: *const c_char,
    project: *const c_char,
) -> c_int {
    let project = if project.is_null() {
        c"".as_ptr()
    } else {
        project
    };
    unsafe {
        application(owner).map_or(-1, |application| {
            cbm_daemon_application_index(application, project, root)
        })
    }
}

unsafe extern "C" fn ui_mutation_begin(
    owner: Native,
    project: *const c_char,
) -> bool {
    unsafe {
        application(owner).is_some_and(|application| {
            cbm_daemon_application_project_mutation_try_begin(
                application,
                project,
            )
        })
    }
}

unsafe extern "C" fn ui_mutation_end(owner: Native, project: *const c_char) {
    unsafe {
        if let Some(application) = application(owner) {
            cbm_daemon_application_project_mutation_end(application, project);
        }
    }
}

unsafe extern "C" fn run_watcher(watcher: Native) -> Native {
    unsafe { cbm_watcher_run(watcher, WATCH_INTERVAL_MS) };
    null_mut()
}

unsafe extern "C" fn run_http(server: Native) -> Native {
    unsafe { cbm_http_server_run(server) };
    null_mut()
}

/// Claim the run before the thread exists, so nothing can free the server in
/// between. Cancel the claim when the thread does not start.
unsafe fn start_http_thread(
    server: Native,
    create: impl FnOnce(Native) -> Result<NativeThread, c_int>,
) -> Result<NativeThread, c_int> {
    unsafe {
        if server.is_null() || !cbm_http_server_schedule_run(server) {
            return Err(-1);
        }
        create(server).map_err(|error| {
            if cbm_http_server_cancel_scheduled_run(server) {
                error
            } else {
                -1
            }
        })
    }
}

unsafe extern "C" fn http_config_load(_context: Native, out: *mut UiConfig) {
    unsafe { cbm_ui_config_load(out) };
}

unsafe extern "C" fn http_server_new(_context: Native, port: c_int) -> Native {
    unsafe { cbm_http_server_new(port) }
}

unsafe extern "C" fn http_server_configure(
    _context: Native,
    server: Native,
    owner: Native,
) {
    unsafe {
        let services = services(owner);
        cbm_http_server_set_watcher(server, services.watcher.get());
        cbm_http_server_set_index_executor(server, ui_index, owner);
        cbm_http_server_set_project_mutation_guard(
            server,
            ui_mutation_begin,
            ui_mutation_end,
            owner,
        );
        cbm_http_server_set_readiness_secret(
            server,
            services.readiness_secret.as_ptr().cast(),
        );
    }
}

unsafe extern "C" fn http_server_stop(_context: Native, server: Native) {
    unsafe { cbm_http_server_stop(server) };
}

unsafe extern "C" fn http_server_free(_context: Native, server: Native) -> bool {
    unsafe { cbm_http_server_free(server) }
}

unsafe extern "C" fn http_thread_start(
    _context: Native,
    owner: Native,
    server: Native,
) -> c_int {
    unsafe {
        match start_http_thread(server, |server| {
            NativeThread::start(run_http, server)
        }) {
            Ok(thread) => {
                services(owner).http_thread.set(Some(thread));
                0
            }
            Err(error) => error,
        }
    }
}

unsafe extern "C" fn http_thread_join(_context: Native, owner: Native) -> c_int {
    let slot = &unsafe { services(owner) }.http_thread;
    let Some(mut thread) = slot.take() else {
        return -1;
    };
    if thread.join() {
        return 0;
    }
    slot.set(Some(thread));
    -1
}

unsafe extern "C" fn http_log_retry(reason: *const c_char, delay_ms: u32) {
    let delay = decimal(delay_ms);
    log(
        WARN,
        c"ui.retry_scheduled",
        // SAFETY: The HTTP lifecycle lends a static string.
        &[
            (c"reason", unsafe { CStr::from_ptr(reason) }),
            (c"delay_ms", &delay),
        ],
    );
}

unsafe extern "C" fn http_log_no_assets() {
    log(
        WARN,
        c"ui.no_assets",
        &[(c"hint", c"rebuild with: just build-ui")],
    );
}

const HTTP_OPS: HttpOps = HttpOps {
    context: null_mut(),
    config_load: http_config_load,
    server_new: http_server_new,
    server_configure: http_server_configure,
    server_stop: http_server_stop,
    server_free: http_server_free,
    thread_start: http_thread_start,
    thread_join: http_thread_join,
    log_retry: http_log_retry,
    log_no_assets: http_log_no_assets,
};

fn decimal(value: impl ToString) -> CString {
    CString::new(value.to_string()).expect("digits have no NUL")
}

/// The watch list file and the last lists read from it.
#[derive(Default)]
struct NamedWatches {
    path: Option<CString>,
    next_load_ms: u64,
    digest: Option<[u8; 32]>,
    /// Valid, but not applied yet.
    candidate: Option<Snapshot>,
    accepted: Option<Snapshot>,
    unavailable: bool,
    apply_warned: bool,
    pending: bool,
    suspended: bool,
}

impl NamedWatches {
    fn read(&mut self, path: &CStr) {
        let Some(content) = named_watch::read_stable(path) else {
            if !self.unavailable {
                log(
                    WARN,
                    c"daemon.named_watch.file_unavailable",
                    &[(c"path", path)],
                );
                self.unavailable = true;
                self.candidate = None;
                self.digest = None;
            }
            return;
        };
        self.unavailable = false;
        // A replaced file can have the same size and time.
        let digest = Some(Sha256::digest(&content).into());
        if digest == self.digest {
            return;
        }
        self.candidate = Snapshot::parse(&content);
        if self.candidate.is_none() {
            log(
                WARN,
                c"daemon.named_watch.invalid_snapshot",
                &[(c"path", path)],
            );
        }
        self.digest = digest;
        self.apply_warned = false;
    }

    unsafe fn reload(&mut self, application: Native, config: Native, now: u64) {
        if now < self.next_load_ms {
            return;
        }
        let Some(path) = self.path.take() else {
            return;
        };
        self.next_load_ms = now.saturating_add(NAMED_WATCH_POLL_MS);
        self.read(&path);
        unsafe { self.apply(&path, application, config) };
        self.path = Some(path);
    }

    unsafe fn apply(
        &mut self,
        path: &CStr,
        application: Native,
        config: Native,
    ) {
        // SAFETY: The daemon thread owns the live application and config, and
        // each snapshot owns the entries it lends.
        unsafe {
            if !cbm_config_get_bool(config, c"auto_watch".as_ptr(), true) {
                if !self.suspended {
                    clear_named_watches(application);
                    self.suspended = true;
                    log(INFO, c"daemon.named_watch.suspended", &[]);
                }
                return;
            }
            let mut pending = false;
            if let Some(mut candidate) = self.candidate.take() {
                if reconcile(application, &mut candidate, &mut pending) {
                    self.pending = pending;
                    self.suspended = false;
                    if pending {
                        for (project, root) in candidate.missing() {
                            log(
                                WARN,
                                c"daemon.named_watch.root_missing",
                                &[(c"project", project), (c"path", root)],
                            );
                        }
                    }
                    self.accepted = Some(candidate);
                    log(INFO, c"daemon.named_watch.applied", &[(c"path", path)]);
                    return;
                }
                self.candidate = Some(candidate);
                if !self.apply_warned {
                    log(
                        WARN,
                        c"daemon.named_watch.apply_pending",
                        &[(c"path", path)],
                    );
                    self.apply_warned = true;
                }
            }
            let Some(accepted) = &mut self.accepted else {
                return;
            };
            if (self.suspended
                || self.pending
                || !cbm_daemon_application_named_watches_match(
                    application,
                    accepted.entries.as_ptr(),
                    accepted.entries.len(),
                ))
                && reconcile(application, accepted, &mut pending)
            {
                if self.suspended {
                    log(INFO, c"daemon.named_watch.resumed", &[]);
                }
                self.pending = pending;
                self.suspended = false;
            }
        }
    }
}

unsafe fn reconcile(
    application: Native,
    snapshot: &mut Snapshot,
    pending: &mut bool,
) -> bool {
    crate::ffi_output::rows(&snapshot.entries);
    unsafe {
        cbm_daemon_application_reconcile_named_watches(
            application,
            snapshot.entries.as_mut_ptr(),
            snapshot.entries.len(),
            lend_mut(pending),
        )
    }
}

unsafe fn clear_named_watches(application: Native) {
    unsafe {
        cbm_daemon_application_reconcile_named_watches(
            application,
            null_mut(),
            0,
            null_mut(),
        );
    }
}

/// Everything the daemon owns above the runtime service.
struct State {
    services: Box<Services>,
    watch_store: Native,
    runtime_config: Native,
    project_locks: Native,
    http: HttpHost,
    http_ops: HttpOps,
    watcher_thread: Option<NativeThread>,
    named_watches: NamedWatches,
}

impl State {
    fn new(http_ops: HttpOps) -> Self {
        Self {
            services: Box::new(Services {
                application: Cell::new(null_mut()),
                watcher: Cell::new(null_mut()),
                http_thread: Cell::new(None),
                readiness_secret: Cell::new([0; SECRET_SIZE]),
            }),
            watch_store: null_mut(),
            runtime_config: null_mut(),
            project_locks: null_mut(),
            http: HttpHost::default(),
            http_ops,
            watcher_thread: None,
            named_watches: NamedWatches::default(),
        }
    }

    fn application(&self) -> Native {
        self.services.application.get()
    }

    /// Build every part without starting a thread. The caller calls `free`
    /// whether or not this works.
    unsafe fn prepare(
        &mut self,
        endpoint: *const c_void,
        permanent: bool,
    ) -> bool {
        let services = &*self.services;
        let secret = services.readiness_secret.as_ptr().cast::<u8>();
        // SAFETY: The endpoint outlives the daemon. State owns every handle.
        unsafe {
            self.http.assets_available = CBM_EMBEDDED_FILE_COUNT > 0;
            if !cbm_secure_random(secret.cast(), SECRET_SIZE) {
                log(
                    ERROR,
                    c"daemon.readiness_secret_failed",
                    &[(c"reason", c"system_rng_unavailable")],
                );
                return false;
            }
            let budget = cbm_mem_budget();
            let cache = cbm_resolve_cache_dir();
            let config_failed = |reason| {
                log(
                    ERROR,
                    c"daemon.runtime_config_open_failed",
                    &[(c"reason", reason)],
                );
                false
            };
            if cache.is_null() || *cache == 0 {
                return config_failed(c"cache_dir_unavailable");
            }
            self.runtime_config = cbm_config_open(cache);
            if self.runtime_config.is_null() {
                return config_failed(c"config_db_unavailable");
            }
            self.project_locks =
                cbm_project_lock_manager_new(endpoint.cast_mut());

            // The settings are read once, so a change applies to the next
            // daemon. Without the watcher everything else still runs (#335).
            let watching = cbm_config_watcher_enabled(self.runtime_config);
            if watching {
                self.watch_store = cbm_store_open_memory();
                let watcher = cbm_watcher_new(
                    self.watch_store,
                    watcher_index,
                    services.owner(),
                );
                services.watcher.set(watcher);
                if !watcher.is_null()
                    && cbm_config_watch_non_git(self.runtime_config)
                {
                    cbm_watcher_set_poll_non_git(watcher, true);
                    log(INFO, c"watcher.non_git", &[(c"mode", c"tree_poll")]);
                }
            } else {
                log(INFO, c"watcher.disabled", &[(c"reason", c"config")]);
            }

            let config = ApplicationConfig {
                watcher: services.watcher.get(),
                config: self.runtime_config,
                worker_ops: null(),
                physical_job_limit: 0,
                aggregate_memory_budget_bytes: budget,
                project_locks: self.project_locks,
                ui_readiness_secret: secret,
                ui_readiness_secret_length: SECRET_SIZE,
            };
            let application = cbm_daemon_application_new(lend(&config));
            services.application.set(application);
            if !application.is_null() && permanent {
                cbm_daemon_application_set_permanent(application, true);
                self.named_watches.path = named_watch_path(application);
            }
            !self.project_locks.is_null()
                && !application.is_null()
                && (!watching
                    || (!self.watch_store.is_null()
                        && !services.watcher.get().is_null()))
        }
    }

    unsafe fn reconcile_http(&mut self, now: u64, force_config_load: bool) {
        let owner = self.services.owner();
        unsafe {
            self.http
                .reconcile(&self.http_ops, owner, now, force_config_load);
        }
    }

    unsafe fn reload_named_watches(&mut self, now: u64) {
        let application = self.application();
        unsafe {
            self.named_watches
                .reload(application, self.runtime_config, now);
        }
    }

    unsafe fn start_background(&mut self) -> bool {
        let watcher = self.services.watcher.get();
        unsafe {
            if !watcher.is_null() {
                self.reload_named_watches(now_ms());
                let Ok(thread) = NativeThread::start(run_watcher, watcher)
                else {
                    return false;
                };
                self.watcher_thread = Some(thread);
            }
            self.reconcile_http(now_ms(), true);
        }
        true
    }

    /// Stop the UI and the watcher. False means that a thread may still run.
    unsafe fn stop_background(&mut self) -> bool {
        let owner = self.services.owner();
        unsafe {
            self.http.stop(&self.http_ops);
            let watcher = self.services.watcher.get();
            if !watcher.is_null() {
                cbm_watcher_stop(watcher);
            }
            if !self.http.join(&self.http_ops, owner) {
                return false;
            }
        }
        if self
            .watcher_thread
            .as_mut()
            .is_some_and(|thread| !thread.join())
        {
            return false;
        }
        self.watcher_thread = None;
        true
    }

    fn shut_down_application(&self) -> bool {
        let stopped = unsafe {
            cbm_daemon_application_shutdown(
                self.application(),
                APPLICATION_SHUTDOWN_MS,
            )
        };
        if !stopped {
            log_component(ERROR, c"daemon.shutdown_timeout", c"operations");
        }
        stopped
    }

    /// End the daemon's work: cancel and reap every job, so the UI and the
    /// watcher cannot start another, then stop their threads and the runtime.
    unsafe fn stop(&mut self, service: Native) {
        if !self.shut_down_application() {
            force_terminate(c"operations");
        }
        if !unsafe { self.stop_background() } {
            force_terminate(c"background");
        }
        if !unsafe { stop_service(service) } {
            force_terminate(c"runtime");
        }
    }

    /// Free every part, borrowers first. When one refuses, the rest may still
    /// be in use, so the process has to end.
    unsafe fn free(mut self) {
        let owner = self.services.owner();
        // SAFETY: Each handle is freed once, after everything that borrows it.
        unsafe {
            if !self.http.dispose(&self.http_ops, owner) {
                force_terminate(c"http_cleanup");
            }
            let application = self.services.application.get();
            if !application.is_null()
                && !cbm_daemon_application_free(application)
            {
                if !log::is_open() {
                    log::open();
                }
                force_terminate(c"application_cleanup");
            }
            self.services.application.set(null_mut());
            cbm_watcher_free(self.services.watcher.replace(null_mut()));
            cbm_store_close(self.watch_store);
            cbm_config_close(self.runtime_config);
            release_handle(
                &mut self.project_locks,
                c"project_lock_manager_cleanup",
                |manager| {
                    cbm_project_lock_manager_free(manager);
                },
            );
            cbm_secure_zero(
                self.services.readiness_secret.as_ptr().cast(),
                SECRET_SIZE,
            );
        }
    }
}

unsafe fn named_watch_path(application: Native) -> Option<CString> {
    let mut buffer = [0; PATH_CAP];
    // SAFETY: The buffer outlives the returned pointer, which is copied.
    unsafe {
        let path = cbm_safe_getenv(
            c"MORI_NAMED_WATCH_FILE".as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            null(),
        );
        if path.is_null() || *path == 0 {
            return None;
        }
        clear_named_watches(application);
        if cbm_hook_path_is_abs(path) {
            return Some(CStr::from_ptr(path).to_owned());
        }
    }
    log(
        WARN,
        c"daemon.named_watch.file_unavailable",
        &[(c"reason", c"absolute_path_required")],
    );
    None
}

unsafe fn stop_service(service: Native) -> bool {
    // SAFETY: The daemon thread owns the service and frees it once.
    unsafe {
        if cbm_daemon_runtime_service_state(service) != EXITED
            && !cbm_daemon_runtime_service_stop(service, RUNTIME_SHUTDOWN_MS)
        {
            log_component(ERROR, c"daemon.shutdown_timeout", c"runtime");
            return false;
        }
        if !cbm_daemon_runtime_service_free(service) {
            log_component(ERROR, c"daemon.cleanup_timeout", c"runtime");
            return false;
        }
    }
    true
}

/// The claims that tell other processes about this daemon. It holds them for
/// its whole life.
struct Coordination {
    endpoint: *const c_void,
    manager: Native,
    lease: Native,
    guard: Native,
    claim: Native,
}

#[derive(Default)]
struct Touched {
    /// The first held file whose path now names another file.
    lost: Option<&'static CStr>,
    /// The first file that is still ours but could not be refreshed.
    transient: Option<&'static CStr>,
}

impl Touched {
    fn note(&mut self, file: &'static CStr, status: c_int) {
        match status {
            0 => self.lost.get_or_insert(file),
            ..0 => self.transient.get_or_insert(file),
            _ => return,
        };
    }

    fn note_cohort(&mut self, file: &'static CStr, status: c_int) {
        let status = match status {
            COHORT_OK => 1,
            COHORT_IO => -1,
            _ => 0,
        };
        self.note(file, status);
    }
}

impl Coordination {
    /// Refresh every held file. A lock whose path names another file
    /// coordinates nothing, and a second daemon could start (#2178). One
    /// failure does not skip the rest.
    unsafe fn touch(&self, service: Native) -> Touched {
        let mut touched = Touched::default();
        // SAFETY: The handles stay live until close.
        unsafe {
            touched.note_cohort(
                c"cohort_daemon_claim",
                cbm_version_cohort_daemon_claim_touch(self.claim),
            );
            touched.note_cohort(
                c"cohort_lease",
                cbm_version_cohort_lease_touch(self.lease),
            );
            touched.note(
                c"participant_guard",
                cbm_daemon_ipc_participant_guard_touch(
                    self.endpoint,
                    self.guard,
                ),
            );
            touched.note(
                c"listener",
                cbm_daemon_runtime_service_touch_listener(service),
            );
        }
        touched
    }

    /// Release the claims, the build lease last. An installer that gets the
    /// lease for itself takes that as proof that this daemon cleaned up.
    fn close(mut self) {
        // SAFETY: Each handle is released once and may already be NULL.
        release_handle(
            &mut self.guard,
            c"participant_guard_cleanup",
            |guard| unsafe {
                cbm_daemon_ipc_participant_guard_release(guard);
            },
        );
        release_handle(
            &mut self.claim,
            c"daemon_claim_cleanup",
            |claim| unsafe {
                cbm_version_cohort_daemon_claim_release(claim);
            },
        );
        release_handle(
            &mut self.lease,
            c"cohort_lease_cleanup",
            |lease| unsafe {
                cbm_version_cohort_lease_release(lease);
            },
        );
        release_handle(
            &mut self.manager,
            c"cohort_manager_cleanup",
            |manager| unsafe {
                cbm_version_cohort_manager_free(manager);
            },
        );
    }
}

/// Serve until the runtime exits. False means that it did not stop in time.
unsafe fn wait_for_lifetime(
    service: Native,
    stop_requested: Option<&AtomicI32>,
    state: &mut State,
    permanent: bool,
    coordination: &Coordination,
) -> bool {
    let initial_deadline = deadline_after(INITIAL_CLIENT_TIMEOUT_MS);
    let mut stopping_deadline = None;
    let mut next_touch = 0;
    let mut touch_degraded = false;
    // SAFETY: The daemon thread owns the service until stop_service.
    let stop = || unsafe {
        cbm_daemon_runtime_service_stop(service, RUNTIME_SHUTDOWN_MS)
    };
    let end = |reason| {
        log(INFO, c"daemon.lifetime_end", &[(c"reason", reason)]);
    };
    loop {
        match unsafe { cbm_daemon_runtime_service_state(service) } {
            EXITED => {
                end(c"runtime_exited");
                return true;
            }
            STOPPING => {
                let deadline = *stopping_deadline
                    .get_or_insert_with(|| deadline_after(RUNTIME_SHUTDOWN_MS));
                if now_ms() >= deadline {
                    return false;
                }
                unsafe {
                    cbm_daemon_runtime_service_wait_exited(service, TICK_MS)
                };
                continue;
            }
            _ => {}
        }
        // Use the total ever admitted. A short first session can start and end
        // between two ticks, and the live count would miss it.
        let admitted = unsafe {
            cbm_daemon_runtime_service_clients_admitted_total(service)
        } > 0;
        if stop_requested.is_some_and(|stop| stop.load(Ordering::SeqCst) != 0) {
            end(c"stop_requested");
            return stop();
        }
        // A permanent daemon exists to wait for clients.
        if !permanent && !admitted && now_ms() >= initial_deadline {
            end(c"initial_window_expired");
            return stop();
        }
        // Exit after losing a file, even when permanent. The next client can
        // then start a daemon, and claiming again would race it.
        if now_ms() >= next_touch {
            next_touch = now_ms() + TOUCH_INTERVAL_MS;
            let touched = unsafe { coordination.touch(service) };
            if let Some(file) = touched.lost {
                log(
                    WARN,
                    c"daemon.lifetime_end",
                    &[(c"reason", c"coordination_file_lost"), (c"file", file)],
                );
                return stop();
            }
            // A read-only remount or a full descriptor table is not a loss.
            // Log only the changes.
            match touched.transient {
                Some(file) if !touch_degraded => log(
                    WARN,
                    c"daemon.coordination_touch_failed",
                    &[(c"file", file)],
                ),
                None if touch_degraded => {
                    log(INFO, c"daemon.coordination_touch_recovered", &[]);
                }
                _ => {}
            }
            touch_degraded = touched.transient.is_some();
        }
        let now = now_ms();
        unsafe {
            state.reconcile_http(now, false);
            state.reload_named_watches(now);
            // Ends a daemon that outlived its last client for a moment to
            // serve others that were still starting.
            cbm_daemon_runtime_service_reconcile_lifetime(service);
            cbm_daemon_runtime_service_wait_exited(service, TICK_MS);
        }
    }
}

fn start_failed(component: &CStr) {
    log_component(ERROR, c"daemon.start_failed", component);
}

/// Join the build cohort and claim the account's daemon role.
unsafe fn coordinate(config: &HostConfig) -> Option<Coordination> {
    // SAFETY: The config lends the endpoint and identity for the daemon's life.
    unsafe {
        let mut held = Coordination {
            endpoint: config.endpoint,
            manager: cbm_version_cohort_manager_new(config.endpoint.cast_mut()),
            lease: null_mut(),
            guard: null_mut(),
            claim: null_mut(),
        };
        let mut conflict: Conflict = zeroed();
        let status = if held.manager.is_null() {
            COHORT_IO
        } else {
            cbm_version_cohort_acquire(
                held.manager,
                &config.identity,
                deadline_after(INITIAL_CLIENT_TIMEOUT_MS),
                lend_mut(&mut held.lease),
                lend_mut(&mut conflict),
            )
        };
        if status != COHORT_OK {
            start_failed(c"cohort");
            cohort_refused(status, &conflict);
            held.close();
            return None;
        }
        if cbm_daemon_ipc_participant_guard_try_join(
            config.endpoint,
            lend_mut(&mut held.guard),
        ) != 1
        {
            start_failed(c"participant");
            diagnostic(b"daemon participant admission failed");
            held.close();
            return None;
        }
        let deadline = deadline_after(CLAIM_TIMEOUT_MS);
        let mut claim = || {
            cbm_version_cohort_daemon_claim_acquire(
                held.manager,
                lend_mut(&mut held.claim),
            )
        };
        let mut status = claim();
        while status == COHORT_BUSY && now_ms() < deadline {
            sleep(Duration::from_millis(u64::from(TICK_MS)));
            status = claim();
        }
        if status != COHORT_OK {
            start_failed(c"claim");
            held.close();
            return None;
        }
        Some(held)
    }
}

unsafe fn cohort_refused(status: c_int, conflict: &Conflict) {
    let mut message = [0u8; MESSAGE_SIZE];
    let formatted = status == COHORT_CONFLICT
        && unsafe {
            cbm_daemon_conflict_format(
                conflict,
                message.as_mut_ptr().cast(),
                MESSAGE_SIZE,
            )
        };
    if status == COHORT_CONFLICT {
        unsafe { cbm_version_cohort_log_conflict(conflict) };
    }
    let text = CStr::from_bytes_until_nul(&message)
        .ok()
        .filter(|_| formatted)
        .unwrap_or(c"daemon exact-build admission failed");
    diagnostic(text.to_bytes());
}

fn log_start(config: &HostConfig, application: Native) {
    // SAFETY: The config lends its strings, and the application is live.
    let (version, cache, budget, jobs, worker_budget) = unsafe {
        let cache = config.identity.cache_fingerprint;
        (
            CStr::from_ptr(config.identity.semantic_version),
            if cache.is_null() {
                c"unavailable"
            } else {
                CStr::from_ptr(cache)
            },
            cbm_mem_budget(),
            cbm_daemon_application_physical_job_limit(application),
            cbm_daemon_application_worker_memory_budget_bytes(application),
        )
    };
    log(
        INFO,
        c"daemon.start",
        &[
            (c"version", version),
            (c"pid", &decimal(std::process::id())),
            (c"cache_fingerprint", cache),
            (c"memory_budget_bytes", &decimal(budget)),
            (c"physical_job_limit", &decimal(jobs)),
            (c"worker_memory_budget_bytes", &decimal(worker_budget)),
        ],
    );
}

/// Serve one daemon generation, from the open log to the released claims.
/// False means that it never served.
unsafe fn serve(
    config: &HostConfig,
    conflict_log: &CStr,
    coordination: Coordination,
) -> bool {
    // SAFETY: The config outlives the daemon. Each handle is released once, in
    // the order that the comments give.
    unsafe {
        let mut reservation = null_mut();
        if cbm_daemon_ipc_lifetime_reservation_try_acquire(
            config.endpoint,
            lend_mut(&mut reservation),
        ) != 1
        {
            start_failed(c"lifetime");
            cbm_daemon_ipc_lifetime_reservation_release(reservation);
            coordination.close();
            log::close();
            return false;
        }
        cbm_mem_init(cbm_mem_ram_fraction_for_total(
            cbm_system_info().total_ram,
        ));
        cbm_http_server_set_binary_path(config.executable_path);
        cbm_index_supervisor_mark_host();

        let mut state = State::new(HTTP_OPS);
        if !state.prepare(config.endpoint, config.permanent) {
            start_failed(c"application");
            state.free();
            log::close();
            cbm_daemon_ipc_lifetime_reservation_release(reservation);
            coordination.close();
            return false;
        }
        let service_config = ServiceConfig {
            endpoint: config.endpoint,
            identity: config.identity,
            conflict_log_path: conflict_log.as_ptr(),
            conflict_log_cap_bytes: CONFLICT_LOG_CAP,
            max_clients: MAX_CLIENTS,
            lease_timeout_ms: LEASE_TIMEOUT_MS,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
            shutdown_timeout_ms: RUNTIME_SHUTDOWN_MS,
            application: cbm_daemon_application_runtime_callbacks(
                state.application(),
            ),
            permanent: config.permanent,
        };
        let service = cbm_daemon_runtime_service_start_reserved(
            lend(&service_config),
            lend_mut(&mut reservation),
        );
        if service.is_null() {
            start_failed(c"runtime");
            // Record the cause before giving up the reservation. A client that
            // sees this daemon go away then finds it, and starts no other.
            if !record_current(config.endpoint, c"runtime") {
                log_component(
                    ERROR,
                    c"daemon.start_failure_record_failed",
                    c"runtime",
                );
            }
        }
        cbm_daemon_ipc_lifetime_reservation_release(reservation);

        let serving = !service.is_null() && {
            let started = state.start_background();
            if started {
                cbm_diag_start();
                log_start(config, state.application());
                if !wait_for_lifetime(
                    service,
                    config.stop_requested.as_ref(),
                    &mut state,
                    config.permanent,
                    &coordination,
                ) {
                    force_terminate(c"runtime");
                }
            } else {
                start_failed(c"background");
            }
            state.stop(service);
            started
        };
        state.free();
        if serving {
            cbm_diag_stop();
            log(INFO, c"daemon.stop", &[]);
        }
        log::close();
        coordination.close();
        serving
    }
}

/// Run the daemon in this process until its lifetime ends. Returns 0 after a
/// clean stop and -1 when it could not start.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_run(config: *const HostConfig) -> c_int {
    // SAFETY: C lends the config, and all it points to, for the call.
    let Some(config) = (unsafe { config.as_ref() }) else {
        return -1;
    };
    if config.endpoint.is_null()
        || config.executable_path.is_null()
        || config.identity.semantic_version.is_null()
        || config.identity.build_fingerprint.is_null()
    {
        return -1;
    }
    let Some(conflict_log) = log::open() else {
        diagnostic(b"daemon log path is not private or safe");
        return -1;
    };
    let Some(coordination) = (unsafe { coordinate(config) }) else {
        log::close();
        return -1;
    };
    if unsafe { serve(config, &conflict_log, coordination) } {
        0
    } else {
        -1
    }
}
