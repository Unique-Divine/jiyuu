use super::*;
use crate::daemon_bootstrap::start_test::{A, Fixture, current_build, identity};
use crate::daemon_runtime::native::{Identity, ServiceConfig as RuntimeConfig};
use crate::daemon_test::TempDir;
use std::{
    fs, os::unix::fs::DirBuilderExt, path::PathBuf, process::Command,
    time::Instant,
};

/// CBM_UI_DEFAULT_PORT. The fake server never opens it.
const PORT: c_int = 9749;

/// A server that fails a set number of times and counts every call.
#[derive(Default)]
struct FakeServer {
    create_failures: usize,
    thread_start_failures: usize,
    server_free_failures: usize,
    config_change_after_load: usize,
    config_loads: Cell<usize>,
    server_create_attempts: Cell<usize>,
    thread_start_attempts: Cell<usize>,
    server_stops: Cell<usize>,
    server_frees: Cell<usize>,
    thread_joins: Cell<usize>,
}

fn count(counter: &Cell<usize>) -> usize {
    counter.set(counter.get() + 1);
    counter.get()
}

unsafe fn fake<'a>(context: Native) -> &'a FakeServer {
    // SAFETY: FakeServer::ops stored a server that outlives the sequence.
    unsafe { &*context.cast::<FakeServer>() }
}

impl FakeServer {
    fn ops(&self) -> HttpOps {
        HttpOps {
            context: (&raw const *self).cast_mut().cast(),
            config_load,
            server_new,
            server_configure,
            server_stop,
            server_free,
            thread_start,
            thread_join,
            ..HTTP_OPS
        }
    }

    fn state(&self) -> State {
        let mut state = State::new(self.ops());
        state.http.assets_available = true;
        state
    }
}

unsafe extern "C" fn config_load(context: Native, out: *mut UiConfig) {
    let fake = unsafe { fake(context) };
    let changed = count(&fake.config_loads) == fake.config_change_after_load;
    unsafe {
        (*out).enabled = true;
        (*out).port = PORT + c_int::from(changed);
    }
}

unsafe extern "C" fn server_new(context: Native, _port: c_int) -> Native {
    let fake = unsafe { fake(context) };
    if count(&fake.server_create_attempts) <= fake.create_failures {
        null_mut()
    } else {
        context
    }
}

unsafe extern "C" fn server_configure(
    _context: Native,
    _server: Native,
    _owner: Native,
) {
}

unsafe extern "C" fn server_stop(context: Native, server: Native) {
    if !server.is_null() {
        count(&unsafe { fake(context) }.server_stops);
    }
}

unsafe extern "C" fn server_free(context: Native, server: Native) -> bool {
    let fake = unsafe { fake(context) };
    server.is_null() || count(&fake.server_frees) > fake.server_free_failures
}

unsafe extern "C" fn thread_start(
    context: Native,
    _owner: Native,
    _server: Native,
) -> c_int {
    let fake = unsafe { fake(context) };
    if count(&fake.thread_start_attempts) <= fake.thread_start_failures {
        -1
    } else {
        0
    }
}

unsafe extern "C" fn thread_join(context: Native, _owner: Native) -> c_int {
    count(&unsafe { fake(context) }.thread_joins);
    0
}

fn sequence(
    fake: &FakeServer,
    timestamps: &[u64],
    active: bool,
    largest: u32,
    next: u64,
) {
    let mut state = fake.state();
    for (index, &now) in timestamps.iter().enumerate() {
        // SAFETY: the fake server and the HTTP operations outlive the sequence.
        unsafe {
            state.reconcile_http(now, index == 0);
        }
    }
    assert_eq!(state.http.started, active);
    assert_eq!(state.http.largest_scheduled_retry_ms, largest);
    assert_eq!(state.http.retry_at_ms, next);
    let owner = state.services.owner();
    // SAFETY: the fake server owns the active HTTP state.
    assert!(unsafe { state.http.dispose(&state.http_ops, owner) });
}

#[test]
fn transient_http_failures() {
    let fake = FakeServer {
        create_failures: 1,
        thread_start_failures: 1,
        ..Default::default()
    };
    sequence(
        &fake,
        &[0, 100, 999, 1000, 1500, 2000, 2999, 3000],
        true,
        2000,
        0,
    );
    assert_eq!(fake.config_loads.get(), 4);
    assert_eq!(fake.server_create_attempts.get(), 3);
    assert_eq!(fake.thread_start_attempts.get(), 2);
    assert_eq!(fake.server_stops.get(), 1);
    assert_eq!(fake.server_frees.get(), 2);
    assert_eq!(fake.thread_joins.get(), 1);
}

#[test]
fn bounded_http_backoff() {
    let times = [0, 1000, 3000, 7000, 15000, 31000, 61000, 91000];
    let fake = FakeServer {
        create_failures: times.len(),
        ..Default::default()
    };
    sequence(&fake, &times, false, 30000, 121000);
    assert_eq!(fake.config_loads.get(), times.len());
    assert_eq!(fake.server_create_attempts.get(), times.len());
    assert_eq!(fake.thread_start_attempts.get(), 0);
    assert_eq!(fake.server_stops.get(), 0);
    assert_eq!(fake.server_frees.get(), 0);
    assert_eq!(fake.thread_joins.get(), 0);
}

#[test]
fn retain_busy_server() {
    let fake = FakeServer {
        server_free_failures: 1,
        config_change_after_load: 2,
        ..Default::default()
    };
    let mut state = fake.state();
    // SAFETY: the fake owns every server, and no worker thread is started.
    unsafe {
        state.reconcile_http(0, true);
        state.reconcile_http(1000, false);
        assert!(!state.http.server.is_null() && !state.http.started);
        assert_eq!(fake.server_create_attempts.get(), 1);
        state.reconcile_http(2000, false);
        assert!(!state.http.server.is_null() && state.http.started);
        assert_eq!(fake.server_create_attempts.get(), 2);
        assert_eq!(fake.thread_start_attempts.get(), 2);
        assert_eq!(fake.server_stops.get(), 1);
        assert_eq!(fake.server_frees.get(), 2);
        assert_eq!(fake.thread_joins.get(), 1);
        let owner = state.services.owner();
        assert!(state.http.dispose(&state.http_ops, owner));
    }
}

unsafe extern "C" {
    fn cbm_daemon_runtime_service_start(config: *const RuntimeConfig) -> Native;
    fn cbm_daemon_ipc_legacy_generation_probe(endpoint: *const c_void) -> c_int;
    fn cbm_daemon_ipc_startup_lock_try_acquire(
        endpoint: *const c_void,
        lock: *mut Native,
    ) -> c_int;
    fn cbm_daemon_ipc_startup_lock_prepare_handoff(lock: Native) -> bool;
    fn cbm_daemon_ipc_startup_lock_release(lock: *mut Native) -> bool;
}

const TIMEOUT: u32 = 2000;
fn service(dir: &TempDir, ep: &Fixture, run: impl FnOnce(Native)) {
    let build = current_build();
    let path = dir.path("conflicts.ndjson");
    let config = RuntimeConfig {
        endpoint: ep.0.cast(),
        identity: Identity {
            semantic_version: c"2.4.0".as_ptr(),
            build_fingerprint: build.as_ptr(),
            cache_fingerprint: null(),
            protocol_abi: 3,
        },
        conflict_log_path: path.as_ptr(),
        conflict_log_cap_bytes: 65536,
        max_clients: 8,
        lease_timeout_ms: 5000,
        request_timeout_ms: TIMEOUT,
        shutdown_timeout_ms: TIMEOUT,
        // SAFETY: no callback is installed. All fields are nullable.
        application: unsafe { std::mem::zeroed() },
        permanent: false,
    };
    // SAFETY: config and all borrowed data remain live through free.
    unsafe {
        let handle = cbm_daemon_runtime_service_start(&config);
        assert!(!handle.is_null());
        run(handle);
        assert!(cbm_daemon_runtime_service_free(handle));
    }
}

#[test]
fn service_owns_participant() {
    let dir = TempDir::new();
    let ep = Fixture::new(&dir);
    // SAFETY: the fixture owns the endpoint and service supplies a live handle.
    unsafe {
        service(&dir, &ep, |handle| {
            assert_eq!(cbm_daemon_ipc_legacy_generation_probe(ep.0), 1);
            assert!(!cbm_daemon_runtime_service_free(handle));
            assert!(cbm_daemon_runtime_service_stop(handle, TIMEOUT));
        });
        assert_eq!(cbm_daemon_ipc_legacy_generation_probe(ep.0), 0);
    }
}

unsafe extern "C" fn no_ui(_context: Native, _out: *mut UiConfig) {}

fn child(dir: &TempDir) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        std::thread::current().name().unwrap(),
        "--nocapture",
    ])
    .env_clear()
    .env("HOME", &dir.0)
    .env("CBM_RUNTIME_DIR", &dir.0)
    .env("CBM_CACHE_DIR", dir.0.join("cache"))
    .env("MORI_HOST_CHILD", "1");
    cmd
}

#[test]
fn lost_participant() {
    let dir = TempDir::new();
    if std::env::var_os("MORI_HOST_CHILD").is_none() {
        let out = child(&dir).output().unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{log}");
        assert!(
            log.lines().any(|line| line.contains("daemon.lifetime_end")
                && line.contains("coordination_file_lost")
                && line.contains("participant_guard")),
            "{log}"
        );
        assert!(!log.contains("initial_window_expired"));
        return;
    }
    let ep = Fixture::new(&dir);
    let path =
        PathBuf::from(ep.address().to_str().unwrap()).with_extension("lock");
    let mut guard = null_mut();
    // SAFETY: the service borrows this endpoint and guard for the lifetime loop.
    unsafe {
        service(&dir, &ep, |handle| {
            assert_eq!(
                cbm_daemon_ipc_participant_guard_try_join(ep.0, &mut guard),
                1
            );
            fs::remove_file(path).unwrap();
            let fake = FakeServer::default();
            let mut state = State::new(HttpOps {
                config_load: no_ui,
                ..fake.ops()
            });
            let coordination = Coordination {
                endpoint: ep.0,
                guard,
            };
            assert!(wait_for_lifetime(
                handle,
                None,
                &mut state,
                false,
                &coordination
            ));
            assert_eq!(cbm_daemon_runtime_service_state(handle), 4);
        });
        assert!(cbm_daemon_ipc_participant_guard_release(&mut guard));
    }
}

fn cached() -> Option<TempDir> {
    if std::env::var_os("MORI_HOST_CHILD").is_some() {
        return None;
    }
    let dir = TempDir::new();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(dir.0.join("cache"))
        .unwrap();
    assert!(child(&dir).status().unwrap().success());
    Some(dir)
}

fn operation_log(dir: &TempDir) -> String {
    fs::read_to_string(dir.0.join("cache/logs/cbm-daemon.log")).unwrap()
}

#[test]
fn early_failure_log() {
    if let Some(dir) = cached() {
        let log = operation_log(&dir);
        assert!(log.contains("daemon.start_failed") && log.contains("lifetime"));
        return;
    }
    let ep = Fixture::keyed(c"0123456789abcdef");
    let build = current_build();
    let mut id = identity(A);
    id.semantic_version = c"second-host".as_ptr();
    id.build_fingerprint = build.as_ptr();
    id.cache_fingerprint = null();
    let mut held = null_mut();
    // SAFETY: the parent directory, endpoint, reservation and identity
    // remain valid through host shutdown.
    unsafe {
        assert_eq!(
            cbm_daemon_ipc_lifetime_reservation_try_acquire(ep.0, &mut held),
            1
        );
        let stop = AtomicI32::new(1);
        let config = HostConfig {
            endpoint: ep.0,
            identity: id,
            executable_path: c"/host-early-log-test".as_ptr(),
            stop_requested: &stop,
            permanent: false,
        };
        assert_eq!(cbm_daemon_host_run(&config), -1);
        cbm_daemon_ipc_lifetime_reservation_release(held);
    }
}

#[test]
fn blocked_config_database() {
    if cached().is_some() {
        return;
    }
    let cache = PathBuf::from(std::env::var_os("CBM_CACHE_DIR").unwrap());
    fs::DirBuilder::new()
        .mode(0o700)
        .create(cache.join("_config.db"))
        .unwrap();
    let ep = Fixture::keyed(c"0123456789abcdef");
    let mut state = State::new(HTTP_OPS);
    // SAFETY: the fresh host state owns its services and borrows a live endpoint.
    unsafe {
        let ok = state.prepare(ep.0, false);
        state.free();
        assert!(!ok);
    }
}

#[test]
fn failed_listener_starts_no_watcher() {
    if std::env::var_os("MORI_HOST_CHILD").is_some() {
        // SAFETY: the parent supplies a private runtime directory.
        let ep = Fixture(unsafe {
            crate::daemon_bootstrap::cbm_daemon_bootstrap_endpoint_new(null())
        });
        assert!(!ep.0.is_null());
        let mut id = identity(
            c"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );
        id.semantic_version = c"host-order-test".as_ptr();
        id.cache_fingerprint = A.as_ptr();
        // SAFETY: the endpoint and identity stay valid during startup.
        assert_eq!(unsafe { run_for_test(ep.0, id, c"/host-order-test") }, -1);
        return;
    }
    let dir = TempDir::new();
    let ep = Fixture::new(&dir);
    let mut lock = null_mut();
    // SAFETY: the test exclusively owns this endpoint and startup lock.
    unsafe {
        assert_eq!(cbm_daemon_ipc_startup_lock_try_acquire(ep.0, &mut lock), 1);
        assert!(cbm_daemon_ipc_startup_lock_prepare_handoff(lock));
        let status = child(&dir).status().unwrap();
        assert!(cbm_daemon_ipc_startup_lock_release(&mut lock));
        assert!(status.success());
    }
    let log = operation_log(&dir);
    assert!(log.contains("daemon.start_failed") && log.contains("runtime"));
    assert!(!log.contains("watcher.start"));
}

fn forced(component: &str, action: impl FnOnce()) {
    if std::env::var_os("MORI_HOST_CHILD").is_some() {
        // Start the two-second shutdown deadline after libtest startup.
        // SAFETY: the alarm belongs to this disposable child process.
        unsafe {
            libc::alarm(2);
        }
        action();
        panic!("forced shutdown returned");
    }
    let dir = TempDir::new();
    let mut proc = child(&dir).spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = proc.try_wait().unwrap() {
            assert_eq!(status.code(), Some(libc::EXIT_FAILURE));
            break;
        }
        if Instant::now() >= end {
            proc.kill().unwrap();
            proc.wait().unwrap();
            panic!("host did not terminate");
        }
        std::thread::yield_now();
    }
    let log = operation_log(&dir);
    assert!(log.contains("daemon.forced_shutdown") && log.contains(component));
}

#[test]
fn bounded_cleanup() {
    forced("coordination_cleanup", || {
        release_or_exit(c"coordination_cleanup", || false)
    });
}

#[test]
fn forced_shutdown() {
    forced("noncooperative_callback", || {
        assert!(log::open().is_some());
        force_terminate(c"noncooperative_callback");
    });
}
