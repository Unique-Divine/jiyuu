//! Time limits that the C tests can change, and points where they can pause.
//! Release builds use the constants and compile the rest to nothing.

#[cfg(feature = "native-engine-test-seams")]
pub use testing::*;

/// How long a disconnecting worker waits for its request to notice
/// cancellation. session_cancel has already run, so this only has to cover a
/// handler that polls between long pipeline stages. Without a limit, one stuck
/// handler once kept a dead daemon's socket and UI port for nine hours.
const ABANDONED_REQUEST_JOIN_TIMEOUT_MS: u32 = 30_000;
/// How long an ephemeral daemon waits for a client that connected but had not
/// finished its HELLO when the last client left.
const EPHEMERAL_LINGER_MS: u32 = 10_000;
/// A rejection from the accept thread drains briefly, because it delays every
/// other connection.
const REJECT_DRAIN_TIMEOUT_MS: u32 = 250;

/// The points that order a HELLO against a rejection from the accept loop.
#[derive(Clone, Copy)]
pub enum HelloPoint {
    ClientConnected = 0,
    ClientSent = 1,
    DaemonRejecting = 2,
    DaemonRejected = 3,
}

#[cfg(not(feature = "native-engine-test-seams"))]
mod release {
    use std::ffi::CStr;

    use super::HelloPoint;

    pub fn hello_point(_point: HelloPoint) {}

    pub fn abandoned_request_join_timeout_ms() -> u32 {
        super::ABANDONED_REQUEST_JOIN_TIMEOUT_MS
    }

    pub fn ephemeral_linger_ms() -> u32 {
        super::EPHEMERAL_LINGER_MS
    }

    pub fn first_frame_timeout_ms(request_timeout_ms: u32) -> u32 {
        request_timeout_ms
    }

    pub fn reject_drain_timeout_ms() -> u32 {
        super::REJECT_DRAIN_TIMEOUT_MS
    }

    pub fn containment_hook(_component: &CStr) -> bool {
        false
    }
}
#[cfg(not(feature = "native-engine-test-seams"))]
pub use release::*;

#[cfg(feature = "native-engine-test-seams")]
mod testing {
    use std::ffi::{CStr, c_char};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};

    use super::super::native::{WAIT_FOREVER, lock};
    use super::HelloPoint;

    type HelloHook = unsafe extern "C" fn(u32);
    type ContainmentHook = unsafe extern "C" fn(*const c_char);

    static HELLO_HOOK: Mutex<Option<HelloHook>> = Mutex::new(None);
    static CONTAINMENT_HOOK: Mutex<Option<ContainmentHook>> = Mutex::new(None);
    /// Zero keeps the release limit.
    static JOIN_TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);
    /// u32::MAX keeps the release limit, and zero expires at once.
    static LINGER_MS: AtomicU32 = AtomicU32::new(u32::MAX);
    static HOLD_PEER_WAITS: AtomicBool = AtomicBool::new(false);

    pub fn hello_point(point: HelloPoint) {
        let hook = *lock(&HELLO_HOOK);
        if let Some(hook) = hook {
            // SAFETY: The test keeps the hook valid until it removes it.
            unsafe { hook(point as u32) };
        }
    }

    pub fn abandoned_request_join_timeout_ms() -> u32 {
        match JOIN_TIMEOUT_MS.load(SeqCst) {
            0 => super::ABANDONED_REQUEST_JOIN_TIMEOUT_MS,
            timeout_ms => timeout_ms,
        }
    }

    pub fn ephemeral_linger_ms() -> u32 {
        match LINGER_MS.load(SeqCst) {
            u32::MAX => super::EPHEMERAL_LINGER_MS,
            timeout_ms => timeout_ms,
        }
    }

    pub fn first_frame_timeout_ms(request_timeout_ms: u32) -> u32 {
        if HOLD_PEER_WAITS.load(SeqCst) {
            WAIT_FOREVER
        } else {
            request_timeout_ms
        }
    }

    pub fn reject_drain_timeout_ms() -> u32 {
        if HOLD_PEER_WAITS.load(SeqCst) {
            WAIT_FOREVER
        } else {
            super::REJECT_DRAIN_TIMEOUT_MS
        }
    }

    /// Reports a stuck request to the test instead of ending the process.
    pub fn containment_hook(component: &CStr) -> bool {
        let hook = *lock(&CONTAINMENT_HOOK);
        if let Some(hook) = hook {
            // SAFETY: As in hello_point().
            unsafe { hook(component.as_ptr()) };
        }
        hook.is_some()
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_runtime_set_hello_hook_for_testing(
        hook: Option<HelloHook>,
    ) {
        *lock(&HELLO_HOOK) = hook;
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_runtime_set_containment_hook_for_testing(
        hook: Option<ContainmentHook>,
    ) {
        *lock(&CONTAINMENT_HOOK) = hook;
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_runtime_set_abandoned_request_join_timeout_for_testing(
        timeout_ms: u32,
    ) {
        JOIN_TIMEOUT_MS.store(timeout_ms, SeqCst);
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_runtime_service_set_ephemeral_linger_timeout_for_testing(
        timeout_ms: u32,
    ) {
        LINGER_MS.store(timeout_ms, SeqCst);
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_daemon_runtime_hold_peer_waits_for_testing(hold: bool) {
        HOLD_PEER_WAITS.store(hold, SeqCst);
    }
}
