//! Entry points for the C suites. Production builds have none.

use super::*;
use crate::ffi_output::written;

/// cbm_daemon_host_http_reconcile_test_result_t
#[repr(C)]
struct SequenceResult {
    config_loads: usize,
    server_create_attempts: usize,
    thread_start_attempts: usize,
    server_stops: usize,
    server_frees: usize,
    thread_joins: usize,
    largest_scheduled_retry_ms: u32,
    next_retry_ms: u64,
    active_after_sequence: bool,
}

/// cbm_daemon_host_http_free_refusal_test_result_t
#[repr(C)]
struct RefusalResult {
    server_create_attempts_after_refusal: usize,
    server_create_attempts: usize,
    thread_start_attempts: usize,
    server_stops: usize,
    server_free_attempts: usize,
    thread_joins: usize,
    retained_after_refusal: bool,
    replacement_active_after_retry: bool,
}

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

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_http_reconcile_sequence_for_test(
    timestamps: *const u64,
    count: usize,
    create_failures: usize,
    thread_start_failures: usize,
    out: *mut SequenceResult,
) -> bool {
    if timestamps.is_null() || count == 0 || out.is_null() {
        return false;
    }
    // SAFETY: The test lends `count` timestamps and one result.
    let timestamps = unsafe { std::slice::from_raw_parts(timestamps, count) };
    if !timestamps.is_sorted() {
        return false;
    }
    let fake = FakeServer {
        create_failures,
        thread_start_failures,
        ..FakeServer::default()
    };
    let mut state = fake.state();
    for (index, now) in timestamps.iter().enumerate() {
        unsafe { state.reconcile_http(*now, index == 0) };
    }
    let http = &state.http;
    let (active, largest, next) = (
        http.started,
        http.largest_scheduled_retry_ms,
        http.retry_at_ms,
    );
    let owner = state.services.owner();
    if !unsafe { state.http.dispose(&state.http_ops, owner) } {
        return false;
    }
    let result = SequenceResult {
        config_loads: fake.config_loads.get(),
        server_create_attempts: fake.server_create_attempts.get(),
        thread_start_attempts: fake.thread_start_attempts.get(),
        server_stops: fake.server_stops.get(),
        server_frees: fake.server_frees.get(),
        thread_joins: fake.thread_joins.get(),
        largest_scheduled_retry_ms: largest,
        next_retry_ms: next,
        active_after_sequence: active,
    };
    unsafe {
        out.write(result);
        written(out, 1);
    }
    true
}

/// Change the port while a server runs, refuse its first free, then retry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_http_reconcile_free_refusal_for_test(
    out: *mut RefusalResult,
) -> bool {
    if out.is_null() {
        return false;
    }
    let fake = FakeServer {
        server_free_failures: 1,
        config_change_after_load: 2,
        ..FakeServer::default()
    };
    let mut state = fake.state();
    unsafe {
        state.reconcile_http(0, true);
        state.reconcile_http(1000, false);
    }
    let creates_after_refusal = fake.server_create_attempts.get();
    let retained = !state.http.server.is_null()
        && !state.http.started
        && creates_after_refusal == 1;
    unsafe { state.reconcile_http(2000, false) };
    let result = RefusalResult {
        server_create_attempts_after_refusal: creates_after_refusal,
        server_create_attempts: fake.server_create_attempts.get(),
        thread_start_attempts: fake.thread_start_attempts.get(),
        server_stops: fake.server_stops.get(),
        server_free_attempts: fake.server_frees.get(),
        thread_joins: fake.thread_joins.get(),
        retained_after_refusal: retained,
        replacement_active_after_retry: !state.http.server.is_null()
            && state.http.started,
    };
    let owner = state.services.owner();
    unsafe {
        out.write(result);
        written(out, 1);
        state.http.dispose(&state.http_ops, owner)
    }
}

/// A server must refuse to be freed while a run is scheduled, and accept it
/// once the failed thread start has cancelled that run.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_host_http_thread_create_failure_lifecycle_for_test()
-> bool {
    // SAFETY: This test owns the server. A refused free leaves it live.
    unsafe {
        let server = cbm_http_server_new(0);
        if server.is_null() {
            return false;
        }
        let mut refused = false;
        let started = start_http_thread(server, |server| {
            refused = !cbm_http_server_free(server);
            Err(-1)
        });
        started.is_err() && refused && cbm_http_server_free(server)
    }
}

/// Prepare and free the state without a listener or a thread.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_state_prepare_for_test(
    endpoint: *const c_void,
) -> bool {
    if endpoint.is_null() {
        return false;
    }
    let mut state = State::new(HTTP_OPS);
    unsafe {
        let prepared = state.prepare(endpoint, false);
        state.free();
        prepared
    }
}

/// Run the lifetime loop over claims that the test holds. The daemon is not
/// permanent, so a loop that misses a loss still ends.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_wait_for_lifetime_for_test(
    service: Native,
    endpoint: *const c_void,
    lease: Native,
    claim: Native,
    guard: Native,
) -> bool {
    // The test keeps the UI off, as a daemon without assets does.
    let fake = FakeServer::default();
    let mut state = State::new(HttpOps {
        config_load: no_ui,
        ..fake.ops()
    });
    let coordination = Coordination {
        endpoint,
        manager: null_mut(),
        lease,
        guard,
        claim,
    };
    unsafe { wait_for_lifetime(service, None, &mut state, false, &coordination) }
}

unsafe extern "C" fn no_ui(_context: Native, _out: *mut UiConfig) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_cleanup_release_until_complete_for_test(
    release: Option<unsafe extern "C" fn(Native) -> bool>,
    context: Native,
) {
    if let Some(release) = release {
        release_or_exit(c"coordination_cleanup", || unsafe { release(context) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_host_force_terminate_for_test(
    component: *const c_char,
) -> ! {
    if log::open().is_some() {
        force_terminate(if component.is_null() {
            c"test"
        } else {
            unsafe { CStr::from_ptr(component) }
        });
    }
    unsafe { libc::_exit(libc::EXIT_FAILURE) }
}
