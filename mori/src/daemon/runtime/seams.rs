//! Test time limits and synchronization points.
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

    pub fn abandoned_request_join_timeout_ms() -> u32 {
        super::ABANDONED_REQUEST_JOIN_TIMEOUT_MS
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
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    use super::super::native::lock;

    type ContainmentHook = unsafe extern "C" fn(*const c_char);

    static CONTAINMENT_HOOK: Mutex<Option<ContainmentHook>> = Mutex::new(None);
    /// Zero keeps the release limit.
    static JOIN_TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);
    pub fn abandoned_request_join_timeout_ms() -> u32 {
        match JOIN_TIMEOUT_MS.load(SeqCst) {
            0 => super::ABANDONED_REQUEST_JOIN_TIMEOUT_MS,
            timeout_ms => timeout_ms,
        }
    }

    /// Reports a stuck request to the test instead of ending the process.
    pub fn containment_hook(component: &CStr) -> bool {
        let hook = *lock(&CONTAINMENT_HOOK);
        if let Some(hook) = hook {
            // SAFETY: The test keeps the hook alive for the call.
            unsafe { hook(component.as_ptr()) };
        }
        hook.is_some()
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
}

#[cfg(test)]
pub(super) static LINGER_MS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(EPHEMERAL_LINGER_MS);

pub fn ephemeral_linger_ms() -> u32 {
    #[cfg(test)]
    {
        LINGER_MS.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(not(test))]
    {
        EPHEMERAL_LINGER_MS
    }
}

#[cfg(test)]
pub(super) static HELLO_HOOK: std::sync::OnceLock<fn(HelloPoint)> =
    std::sync::OnceLock::new();
#[cfg(test)]
pub(super) static HOLD_PEERS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn hello_point(_point: HelloPoint) {
    #[cfg(test)]
    if let Some(hook) = HELLO_HOOK.get() {
        hook(_point);
    }
}

fn peer_timeout(ms: u32) -> u32 {
    #[cfg(test)]
    if HOLD_PEERS.load(std::sync::atomic::Ordering::SeqCst) {
        return super::native::WAIT_FOREVER;
    }
    ms
}

pub fn first_frame_timeout_ms(request_timeout_ms: u32) -> u32 {
    peer_timeout(request_timeout_ms)
}
pub fn reject_drain_timeout_ms() -> u32 {
    peer_timeout(REJECT_DRAIN_TIMEOUT_MS)
}
