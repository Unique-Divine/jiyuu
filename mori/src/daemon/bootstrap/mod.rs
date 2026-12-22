//! Per-account daemon startup. One client of many starts the daemon and the
//! others wait for it, with the startup lock deciding which.

mod production;
mod start_failure;

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::Duration;

use crate::ffi_output::{lend, lend_mut, written};
use crate::project_lock::Endpoint;
use crate::startup::ProcessRole;

pub(crate) use production::{
    cbm_version_cohort_acquire, cbm_version_cohort_lease_release,
    cbm_version_cohort_log_conflict, cbm_version_cohort_manager_free,
    cbm_version_cohort_manager_new,
};
pub(crate) use start_failure::{
    StartFailure, log_directory, record_current, write_line,
};

pub(crate) type Native = *mut c_void;

const PATH_CAP: usize = 4096;
const KEY_SIZE: usize = 17;
const RETRY: Duration = Duration::from_millis(1);
const CLEANUP_MS: u32 = 500;
/// How often a waiting client reads the start-failure log. The wait itself
/// ticks every millisecond.
const FAILURE_CHECK_MS: u64 = 50;
/// Accept a record this much older than the client's own spawn. A sibling
/// client's failed attempt is the same evidence, and the clock has
/// one-second steps.
const FAILURE_SKEW_S: u64 = 2;

const INTERNAL_ARG: &CStr = c"--cbm-daemon-internal";
const PERMANENT_ARG: &CStr = c"--cbm-daemon-permanent";

// cbm_daemon_bootstrap_status_t
const FAILED: c_int = 0;
const BYPASSED: c_int = 1;
pub(crate) const CONNECTED: c_int = 2;
const CONFLICT: c_int = 3;

// cbm_daemon_bootstrap_probe_status_t
const PROBE_ERROR: c_int = 0;
const PROBE_UNAVAILABLE: c_int = 1;
const PROBE_RESERVED: c_int = 2;
const PROBE_CONNECTED: c_int = 3;
const PROBE_CONFLICT: c_int = 4;
const PROBE_TERMINAL: c_int = 5;

// cbm_version_cohort_status_t
pub(crate) const COHORT_OK: c_int = 0;
pub(crate) const COHORT_CONFLICT: c_int = 1;
pub(crate) const COHORT_BUSY: c_int = 2;
pub(crate) const COHORT_IO: c_int = 4;

// cbm_daemon_runtime_connect_status_t
const CONNECT_ERROR: c_int = 0;
const CONNECT_CONFLICT: c_int = 2;
const CONNECT_REJECTED: c_int = 3;

pub(crate) const MESSAGE_SIZE: usize = 512;
const REMEDY_SIZE: usize = 640;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct BuildIdentity {
    pub(crate) semantic_version: *const c_char,
    pub(crate) build_fingerprint: *const c_char,
    pub(crate) cache_fingerprint: *const c_char,
    protocol_abi: u32,
    store_abi: u32,
    feature_abi: u32,
}

/// The two builds of a refused HELLO. Only C reads the text fields.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Conflict {
    status: c_int,
    active_version: [u8; 64],
    active_build: [u8; 65],
    requested_version: [u8; 64],
    requested_build: [u8; 65],
    active_cache: [u8; 65],
    requested_cache: [u8; 65],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ConnectResult {
    status: c_int,
    hello_status: c_int,
    client_id: u64,
    authenticated_process_id: u64,
    muted_holder_pid: u64,
    conflict: Conflict,
    // A literal, so the lint for repeated declarations can compare it.
    message: [u8; 512],
}

#[repr(C)]
pub(crate) struct BootstrapConfig {
    role: c_int,
    pub(crate) endpoint: *const c_void,
    pub(crate) identity: *const BuildIdentity,
    executable_path: *const c_char,
    connect_timeout_ms: u32,
    pub(crate) startup_timeout_ms: u32,
    spawn_permanent: bool,
}

#[repr(C)]
pub(crate) struct BootstrapResult {
    status: c_int,
    pub(crate) client: Native,
    connect_result: ConnectResult,
    daemon_spawned: bool,
    message: [u8; MESSAGE_SIZE],
    // The caller fills this one.
    remedy: [u8; REMEDY_SIZE],
}

#[repr(C)]
struct LaunchSpec {
    executable_path: *const c_char,
    argv: [*const c_char; 4],
    argc: usize,
    detached: bool,
    inherit_standard_handles: bool,
    use_shell: bool,
}

type Probe = unsafe extern "C" fn(
    Native,
    *const c_void,
    *const BuildIdentity,
    u32,
    *mut Native,
    *mut ConnectResult,
) -> c_int;

/// The operating system and runtime boundary. C tests supply their own.
#[repr(C)]
struct Ops {
    context: Native,
    cohort_acquire: Option<
        unsafe extern "C" fn(
            Native,
            *const c_void,
            *const BuildIdentity,
            u64,
            *mut Native,
            *mut Conflict,
        ) -> c_int,
    >,
    cohort_release: Option<unsafe extern "C" fn(Native, Native)>,
    probe: Option<Probe>,
    startup_lock_try_acquire: Option<
        unsafe extern "C" fn(Native, *const c_void, *mut Native) -> c_int,
    >,
    startup_lock_prepare_handoff:
        Option<unsafe extern "C" fn(Native, Native) -> bool>,
    startup_lock_release:
        Option<unsafe extern "C" fn(Native, *mut Native) -> bool>,
    spawn_daemon:
        Option<unsafe extern "C" fn(Native, *const LaunchSpec) -> bool>,
    visible_diagnostic: Option<unsafe extern "C" fn(Native, *const c_char)>,
    start_failure_probe: Option<
        unsafe extern "C" fn(
            Native,
            *const c_void,
            u64,
            *mut StartFailure,
        ) -> c_int,
    >,
}

// Compiled only for 64-bit Unix. The header asserts the same sizes.
const _: () = {
    assert!(size_of::<BuildIdentity>() == 40);
    assert!(size_of::<Conflict>() == 392);
    assert!(size_of::<ConnectResult>() == 936);
    assert!(size_of::<BootstrapConfig>() == 48);
    assert!(size_of::<BootstrapResult>() == 2112);
    assert!(size_of::<LaunchSpec>() == 56);
    assert!(size_of::<Ops>() == 80);
};

unsafe extern "C" {
    fn cbm_now_ms() -> u64;
    fn cbm_safe_getenv(
        name: *const c_char,
        buffer: *mut c_char,
        size: usize,
        fallback: *const c_char,
    ) -> *const c_char;
    fn cbm_daemon_rendezvous_key(out: *mut c_char) -> bool;
    fn cbm_daemon_ipc_endpoint_new(
        key: *const c_char,
        runtime_parent: *const c_char,
    ) -> *mut Endpoint;
    pub(crate) fn cbm_daemon_conflict_format(
        conflict: *const Conflict,
        out: *mut c_char,
        size: usize,
    ) -> bool;
}

pub(crate) fn now_ms() -> u64 {
    unsafe { cbm_now_ms() }
}

pub(crate) fn deadline_after(timeout_ms: u32) -> u64 {
    now_ms().saturating_add(u64::from(timeout_ms))
}

/// Retry a native release for a short time. False means that the process
/// must exit, because only the operating system can release the claim.
pub(crate) fn released_in_time(mut release: impl FnMut() -> bool) -> bool {
    let deadline = deadline_after(CLEANUP_MS);
    while !release() {
        if now_ms() >= deadline {
            return false;
        }
        sleep(RETRY);
    }
    true
}

/// Write to stderr without panicking when it is closed.
pub(crate) fn diagnostic(text: &[u8]) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(&[b"mori: ", text, b"\n"].concat());
}

fn cleanup_fail_stop(component: &str) -> ! {
    diagnostic(
        format!(
            "coordination cleanup failed ({component}); terminating so the \
             OS releases retained claims"
        )
        .as_bytes(),
    );
    unsafe { libc::_exit(libc::EXIT_FAILURE) }
}

/// Copy text into a C buffer, cutting it as snprintf does.
fn put(out: &mut [u8], text: &[u8]) {
    let Some(room) = out.len().checked_sub(1) else {
        return;
    };
    let length = text.len().min(room);
    out[..length].copy_from_slice(&text[..length]);
    out[length] = 0;
    crate::ffi_output::bytes(&out[..=length]);
}

fn text(buffer: &[u8]) -> &[u8] {
    CStr::from_bytes_until_nul(buffer).map_or(&[], CStr::to_bytes)
}

fn requires_client(role: c_int) -> bool {
    role == ProcessRole::McpClient as c_int
        || role == ProcessRole::HookClient as c_int
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_process_role_requires_client(role: c_int) -> bool {
    requires_client(role)
}

/// The runtime parent to use: the explicit one, then CBM_RUNTIME_DIR, or NULL
/// for the account-wide default. The override goes through the same checks as
/// the default (#1574, #1621), and a value too long for the buffer reads as
/// unset, so half a path never becomes a runtime parent.
unsafe fn runtime_parent(
    explicit: *const c_char,
    buffer: &mut [c_char; PATH_CAP],
) -> *const c_char {
    if !explicit.is_null() {
        return explicit;
    }
    let value = unsafe {
        cbm_safe_getenv(
            c"CBM_RUNTIME_DIR".as_ptr(),
            buffer.as_mut_ptr(),
            PATH_CAP,
            null(),
        )
    };
    if value.is_null() || unsafe { *value } == 0 {
        null()
    } else {
        value
    }
}

#[cfg(feature = "native-engine-test-seams")]
mod test_seams {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    static DEFAULT_RUNTIME_FORBIDDEN: AtomicBool = AtomicBool::new(false);

    pub(super) fn default_runtime_forbidden() -> bool {
        DEFAULT_RUNTIME_FORBIDDEN.load(Ordering::Relaxed)
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_bootstrap_forbid_default_runtime_for_test(
        forbid: bool,
    ) {
        DEFAULT_RUNTIME_FORBIDDEN.store(forbid, Ordering::Relaxed);
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_daemon_bootstrap_default_runtime_refused_for_test(
        explicit: *const c_char,
    ) -> bool {
        // SAFETY: The caller lends a C string or NULL.
        default_runtime_forbidden()
            && unsafe { runtime_parent(explicit, &mut [0; PATH_CAP]) }.is_null()
    }
}

/// Every product endpoint comes from here, so no caller can miss the
/// CBM_RUNTIME_DIR override.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_endpoint_new(
    explicit: *const c_char,
) -> Native {
    let mut key = [0; KEY_SIZE];
    if !unsafe { cbm_daemon_rendezvous_key(key.as_mut_ptr()) } {
        return null_mut();
    }
    let mut buffer = [0; PATH_CAP];
    // SAFETY: The caller lends a C string or NULL, and buffer outlives parent.
    let parent = unsafe { runtime_parent(explicit, &mut buffer) };
    #[cfg(feature = "native-engine-test-seams")]
    if parent.is_null() && test_seams::default_runtime_forbidden() {
        diagnostic(
            b"test run refused the default daemon runtime directory (no \
              explicit parent and CBM_RUNTIME_DIR unset): the developer's \
              live daemon listens there",
        );
        return null_mut();
    }
    unsafe { cbm_daemon_ipc_endpoint_new(key.as_ptr(), parent) }.cast()
}

/// The child runs the executable directly with one or two hidden arguments,
/// outside the client's session and without its standard streams. Only
/// `daemon start` asks for a permanent daemon.
unsafe fn launch_spec(
    executable: *const c_char,
    permanent: bool,
) -> Option<LaunchSpec> {
    if executable.is_null() || unsafe { *executable } == 0 {
        return None;
    }
    let permanent_arg = if permanent {
        PERMANENT_ARG.as_ptr()
    } else {
        null()
    };
    Some(LaunchSpec {
        executable_path: executable,
        argv: [executable, INTERNAL_ARG.as_ptr(), permanent_arg, null()],
        argc: if permanent { 3 } else { 2 },
        detached: true,
        inherit_standard_handles: false,
        use_shell: false,
    })
}

unsafe fn launch_spec_init(
    executable: *const c_char,
    permanent: bool,
    out: *mut LaunchSpec,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: C lends the executable path and writable space for one spec.
    unsafe {
        let Some(spec) = launch_spec(executable, permanent) else {
            return false;
        };
        out.write(spec);
        written(out, 1);
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_launch_spec_init(
    executable: *const c_char,
    out: *mut LaunchSpec,
) -> bool {
    unsafe { launch_spec_init(executable, false, out) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_launch_spec_init_permanent(
    executable: *const c_char,
    out: *mut LaunchSpec,
) -> bool {
    unsafe { launch_spec_init(executable, true, out) }
}

fn finishable(probe: c_int) -> bool {
    matches!(probe, PROBE_CONNECTED | PROBE_CONFLICT)
}

/// A live or stopping generation holds the endpoint.
fn occupied(probe: c_int) -> bool {
    matches!(probe, PROBE_RESERVED | PROBE_TERMINAL)
}

/// The callbacks of a validated Ops table.
#[derive(Clone, Copy)]
struct Calls<'a> {
    ops: &'a Ops,
    config: &'a BootstrapConfig,
}

impl<'a> Calls<'a> {
    fn new(config: &'a BootstrapConfig, ops: &'a Ops) -> Option<Self> {
        let valid = !config.endpoint.is_null()
            && !config.identity.is_null()
            && !config.executable_path.is_null()
            // SAFETY: A non-null path is a live C string.
            && unsafe { *config.executable_path } != 0
            && config.connect_timeout_ms > 0
            && config.startup_timeout_ms > 0
            && ops.cohort_acquire.is_some()
            && ops.cohort_release.is_some()
            && ops.probe.is_some()
            && ops.startup_lock_try_acquire.is_some()
            && ops.startup_lock_prepare_handoff.is_some()
            && ops.startup_lock_release.is_some()
            && ops.spawn_daemon.is_some();
        valid.then_some(Self { ops, config })
    }

    /// Show the message that is already in the result.
    fn show(&self, message: &[u8; MESSAGE_SIZE]) {
        if let Some(show) = self.ops.visible_diagnostic {
            unsafe { show(self.ops.context, message.as_ptr().cast()) };
        }
    }

    fn release_cohort(&self, cohort: Native) {
        unsafe {
            self.ops.cohort_release.unwrap()(self.ops.context, cohort);
        }
    }

    /// `Err` means that the lock state is unknown.
    fn try_lock(self) -> Result<Option<StartupLock<'a>>, ()> {
        let mut handle = null_mut();
        let status = unsafe {
            self.ops.startup_lock_try_acquire.unwrap()(
                self.ops.context,
                self.config.endpoint,
                lend_mut(&mut handle),
            )
        };
        match status {
            0 => Ok(None),
            1 if !handle.is_null() => Ok(Some(StartupLock {
                ops: self.ops,
                handle,
            })),
            _ => Err(()),
        }
    }
}

/// Serializes daemon launches. Dropping it releases the native lock or ends
/// the process.
struct StartupLock<'a> {
    ops: &'a Ops,
    handle: Native,
}

impl Drop for StartupLock<'_> {
    fn drop(&mut self) {
        let release = self.ops.startup_lock_release.unwrap();
        if !released_in_time(|| {
            unsafe { release(self.ops.context, lend_mut(&mut self.handle)) };
            self.handle.is_null()
        }) {
            cleanup_fail_stop("startup_lock_cleanup");
        }
    }
}

enum Outcome {
    Probe(c_int),
    /// The daemon recorded why it could not start, and the result has the text.
    StartFailed,
}

struct Attempt<'a> {
    calls: Calls<'a>,
    result: &'a mut BootstrapResult,
    deadline: u64,
    client: Native,
    connect: ConnectResult,
    /// Kept across probes. A later probe can skip the connect and report no
    /// holder, but the timeout message must still name one seen earlier.
    muted_holder_pid: u64,
    generation_observed: bool,
    spawned_at_s: u64,
    next_failure_check_ms: u64,
}

impl Attempt<'_> {
    fn probe(&mut self) -> c_int {
        let config = self.calls.config;
        // SAFETY: Every field is valid when zeroed.
        self.connect = unsafe { zeroed() };
        self.client = null_mut();
        let status = unsafe {
            self.calls.ops.probe.unwrap()(
                self.calls.ops.context,
                config.endpoint,
                config.identity,
                config.connect_timeout_ms,
                lend_mut(&mut self.client),
                lend_mut(&mut self.connect),
            )
        };
        if self.connect.muted_holder_pid != 0 {
            self.muted_holder_pid = self.connect.muted_holder_pid;
        }
        status
    }

    fn pause_and_probe(&mut self) -> c_int {
        let remaining = self.deadline.saturating_sub(now_ms());
        sleep(RETRY.min(Duration::from_millis(remaining)));
        self.probe()
    }

    /// After this attempt launched a daemon, look for the reason that it or a
    /// sibling's daemon could not start. Relaunching one that always fails
    /// would only use up the deadline (#1828).
    fn start_failed(&mut self, force: bool) -> bool {
        let Some(probe) = self.calls.ops.start_failure_probe else {
            return false;
        };
        let now = now_ms();
        if self.spawned_at_s == 0 || (!force && now < self.next_failure_check_ms)
        {
            return false;
        }
        self.next_failure_check_ms = now + FAILURE_CHECK_MS;
        let mut failure = StartFailure::default();
        let found = unsafe {
            probe(
                self.calls.ops.context,
                self.calls.config.endpoint,
                self.spawned_at_s.saturating_sub(FAILURE_SKEW_S),
                lend_mut(&mut failure),
            )
        };
        if found != 1 {
            return false;
        }
        let logs = log_directory();
        put(
            &mut self.result.message,
            &failure.describe(logs.as_deref().map(CStr::to_bytes)),
        );
        true
    }

    fn launch(&mut self, lock: &StartupLock<'_>) -> bool {
        let ops = lock.ops;
        let config = self.calls.config;
        self.spawned_at_s = start_failure::wall_clock_s();
        // SAFETY: The validated config lends a nonempty executable path.
        let Some(spec) = (unsafe {
            launch_spec(config.executable_path, config.spawn_permanent)
        }) else {
            return false;
        };
        unsafe {
            ops.startup_lock_prepare_handoff.unwrap()(ops.context, lock.handle)
                && ops.spawn_daemon.unwrap()(ops.context, lend(&spec))
        }
    }

    /// Wait for a daemon, launching one when the endpoint is free. A
    /// generation that goes away during the wait can be replaced, and the
    /// lock and second probe keep two clients from both replacing it.
    fn wait(&mut self, mut probe: c_int) -> Outcome {
        while now_ms() < self.deadline {
            if self.start_failed(false) {
                return Outcome::StartFailed;
            }
            if occupied(probe) {
                self.generation_observed = true;
                probe = self.pause_and_probe();
                continue;
            }
            if probe != PROBE_UNAVAILABLE {
                return Outcome::Probe(probe);
            }

            let lock = match self.calls.try_lock() {
                Ok(Some(lock)) => lock,
                Ok(None) => {
                    probe = self.pause_and_probe();
                    continue;
                }
                Err(()) => return Outcome::Probe(PROBE_ERROR),
            };
            probe = self.probe();
            if occupied(probe) {
                self.generation_observed = true;
                continue;
            }
            if probe != PROBE_UNAVAILABLE {
                return Outcome::Probe(probe);
            }
            // A daemon writes its failure record before it gives up its
            // lifetime reservation, so this read sees a predecessor's.
            if self.start_failed(true) {
                return Outcome::StartFailed;
            }
            if !self.launch(&lock) {
                return Outcome::Probe(PROBE_ERROR);
            }
            self.result.daemon_spawned = true;

            // Hold the lock only until the child is observable. Its own
            // teardown needs the lock, so holding it longer can deadlock.
            loop {
                probe = self.pause_and_probe();
                if occupied(probe) {
                    self.generation_observed = true;
                    break;
                }
                if probe != PROBE_UNAVAILABLE {
                    return Outcome::Probe(probe);
                }
                if self.start_failed(false) {
                    return Outcome::StartFailed;
                }
                if now_ms() >= self.deadline {
                    return Outcome::Probe(probe);
                }
            }
        }
        Outcome::Probe(probe)
    }

    fn finish(&mut self, probe: c_int) {
        self.result.connect_result = self.connect;
        if probe == PROBE_CONNECTED {
            if !self.client.is_null() {
                self.result.client = self.client;
                self.result.status = CONNECTED;
            }
            return;
        }
        self.result.status = CONFLICT;
        let reason = text(&self.connect.message);
        put(
            &mut self.result.message,
            if reason.is_empty() {
                b"CBM could not start because a conflicting CBM process is \
                  active; close all CBM sessions and commands, then retry. If \
                  a permanent daemon from another build is running, `mori \
                  daemon stop` retires it"
            } else {
                reason
            },
        );
        self.calls.show(&self.result.message);
    }

    fn time_out(&mut self) {
        let timeout = self.calls.config.startup_timeout_ms;
        let message = if self.muted_holder_pid != 0 {
            format!(
                "CBM daemon endpoint is held by pid {} but that process \
                 answered no rendezvous within {timeout} ms; the daemon \
                 runtime is likely dead — stop that process, then retry",
                self.muted_holder_pid
            )
        } else if self.generation_observed {
            format!(
                "CBM daemon is active or starting but could not accept this \
                 client within {timeout} ms"
            )
        } else {
            format!("CBM daemon could not start within {timeout} ms")
        };
        put(&mut self.result.message, message.as_bytes());
    }

    fn run(&mut self) {
        let first = self.probe();
        let outcome = if finishable(first) {
            Outcome::Probe(first)
        } else {
            self.generation_observed = occupied(first);
            self.wait(first)
        };
        match outcome {
            Outcome::Probe(probe) if finishable(probe) => {
                return self.finish(probe);
            }
            Outcome::Probe(_) => self.time_out(),
            Outcome::StartFailed => {}
        }
        self.calls.show(&self.result.message);
    }
}

/// Fill the result for a cohort that refused this build.
fn cohort_refused(
    calls: &Calls<'_>,
    status: c_int,
    conflict: &Conflict,
    result: &mut BootstrapResult,
) {
    let conflicting = status == COHORT_CONFLICT;
    result.status = if conflicting { CONFLICT } else { FAILED };
    let formatted = conflicting
        && unsafe {
            cbm_daemon_conflict_format(
                conflict,
                result.message.as_mut_ptr().cast(),
                MESSAGE_SIZE,
            )
        };
    if !formatted {
        let reason = if status == COHORT_BUSY {
            "another CBM activation is in progress"
        } else {
            "exact-build admission could not be verified"
        };
        put(
            &mut result.message,
            format!("CBM daemon could not start: {reason}").as_bytes(),
        );
    }
    calls.show(&result.message);
}

fn execute_with(
    config: Option<&BootstrapConfig>,
    ops: Option<&Ops>,
    result: &mut BootstrapResult,
) {
    let role =
        config.map_or(ProcessRole::Invalid as c_int, |config| config.role);
    if !requires_client(role) {
        result.status = BYPASSED;
        return;
    }
    let Some(calls) = config
        .zip(ops)
        .and_then(|(config, ops)| Calls::new(config, ops))
    else {
        return;
    };
    let deadline = deadline_after(calls.config.startup_timeout_ms);
    let mut cohort = null_mut();
    // SAFETY: Every field is valid when zeroed.
    let mut conflict: Conflict = unsafe { zeroed() };
    let status = unsafe {
        calls.ops.cohort_acquire.unwrap()(
            calls.ops.context,
            calls.config.endpoint,
            calls.config.identity,
            deadline,
            lend_mut(&mut cohort),
            lend_mut(&mut conflict),
        )
    };
    if status != COHORT_OK {
        cohort_refused(&calls, status, &conflict, result);
        if !cohort.is_null() {
            calls.release_cohort(cohort);
        }
        return;
    }
    Attempt {
        calls,
        result,
        deadline,
        client: null_mut(),
        connect: unsafe { zeroed() },
        muted_holder_pid: 0,
        generation_observed: false,
        spawned_at_s: 0,
        next_failure_check_ms: 0,
    }
    .run();
    calls.release_cohort(cohort);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_execute_with_ops(
    config: *const BootstrapConfig,
    ops: *const Ops,
    result_out: *mut BootstrapResult,
) -> c_int {
    if result_out.is_null() {
        return FAILED;
    }
    // SAFETY: C lends the config and callbacks for the call, and writable
    // space for one result, where every field is valid when zeroed.
    unsafe {
        result_out.write_bytes(0, 1);
        execute_with(config.as_ref(), ops.as_ref(), &mut *result_out);
        written(result_out, 1);
        // An unknown role still leaves BYPASSED in the result, as callers of
        // the C version saw it.
        if config
            .as_ref()
            .is_none_or(|config| config.role == ProcessRole::Invalid as c_int)
        {
            return FAILED;
        }
        (*result_out).status
    }
}

/// Connect to the account's daemon, starting it when there is none.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_daemon_bootstrap_execute(
    config: *const BootstrapConfig,
    result_out: *mut BootstrapResult,
) -> c_int {
    let context = production::Context::default();
    let ops = production::ops(&context);
    unsafe { cbm_daemon_bootstrap_execute_with_ops(config, &ops, result_out) }
}

/// Decide what a failed connect says about the endpoint. `lifetime` is 1 for
/// a held reservation, 0 for a free one and -1 for an error.
fn classify_failed_connect(connect: &ConnectResult, lifetime: c_int) -> c_int {
    match connect.status {
        CONNECT_CONFLICT => PROBE_CONFLICT,
        CONNECT_REJECTED => {
            let message = text(&connect.message);
            let says = |phrase: &[u8]| {
                message.windows(phrase.len()).any(|part| part == phrase)
            };
            if says(b"stopping") || says(b"shutting down") {
                PROBE_TERMINAL
            } else {
                // Any other refusal proves that a daemon answered.
                PROBE_RESERVED
            }
        }
        // A live process took the connection and answered nothing. It owns
        // the endpoint whatever the advisory locks say, and a client that
        // read this as absence would launch daemons that cannot start.
        CONNECT_ERROR if connect.muted_holder_pid != 0 => PROBE_RESERVED,
        status => match lifetime {
            1 => PROBE_RESERVED,
            0 if status == CONNECT_ERROR => PROBE_UNAVAILABLE,
            _ => PROBE_ERROR,
        },
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_bootstrap_classify_failed_connect(
    connect: *const ConnectResult,
    lifetime: c_int,
) -> c_int {
    // SAFETY: C lends one initialized result or NULL.
    unsafe { connect.as_ref() }
        .map_or(PROBE_ERROR, |it| classify_failed_connect(it, lifetime))
}
