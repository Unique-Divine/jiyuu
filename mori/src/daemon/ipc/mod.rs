//! The authenticated local transport of the daemon: one Unix socket per
//! instance, in a directory only its user can enter.

mod frame;
mod socket_record;

#[cfg(feature = "native-engine-abi")]
mod connection;
#[cfg(feature = "native-engine-abi")]
mod diagnostics;
#[cfg(feature = "native-engine-abi")]
mod endpoint;
#[cfg(feature = "native-engine-abi")]
mod frontend_queue;
#[cfg(feature = "native-engine-abi")]
mod locks;
#[cfg(feature = "native-engine-abi")]
mod native;
#[cfg(feature = "native-engine-abi")]
mod private_dir;
#[cfg(feature = "native-engine-abi")]
mod publication;
#[cfg(all(test, feature = "c-backend"))]
mod seams;
#[cfg(feature = "native-engine-abi")]
mod sys;
#[cfg(test)]
mod tests;

pub use frame::{FRAME_HEADER_SIZE, FrameHeader, FrameKind, MAX_FRAME_PAYLOAD};
pub use socket_record::{
    ANCHOR_NAME_CAPACITY, SOCKET_RECORD_SIZE, SocketRecord, SocketRecordKind,
};

pub const INSTANCE_KEY_SIZE: usize = 16;

/// Checks the endpoint key before it can become part of a socket name.
pub fn valid_instance_key(key: &[u8]) -> bool {
    key.len() == INSTANCE_KEY_SIZE
        && key
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Keep starters out until the cache rename commits. Older daemons can
/// listen without holding a lifetime reservation or publishing an identity.
#[cfg(all(
    feature = "native-engine-abi",
    any(feature = "c-backend", not(feature = "native-engine-test-seams"))
))]
pub(crate) fn idle_endpoints(
    runtime: Option<&std::ffi::CStr>,
) -> Option<Vec<locks::StartupLock>> {
    use std::os::fd::AsRawFd;
    let key = std::ffi::CString::new(format!(
        "{:016x}",
        crate::daemon_service::rendezvous_key()
    ))
    .ok()?;
    let default = endpoint::Endpoint::new(&key, None)?;
    let mut endpoints = vec![default];
    if let Some(runtime) = runtime {
        let custom = endpoint::Endpoint::new(&key, Some(runtime))?;
        if !custom.is_same_namespace(&endpoints[0]) {
            endpoints.push(custom);
        }
    }
    endpoints
        .iter()
        .map(|endpoint| {
            let startup = locks::StartupLock::try_acquire(endpoint).ok()??;
            if locks::LifetimeReservation::probe(endpoint).ok()?.is_some() {
                return None;
            }
            let (address, length) = endpoint::socket_address(&endpoint.address)?;
            let socket = connection::new_socket()?;
            // SAFETY: the nonblocking socket and address are live for this call.
            let result = unsafe {
                libc::connect(
                    socket.as_raw_fd(),
                    (&raw const address).cast(),
                    length,
                )
            };
            (result < 0
                && matches!(sys::errno(), libc::ENOENT | libc::ECONNREFUSED))
            .then_some(startup)
        })
        .collect()
}

#[cfg(all(test, feature = "c-backend"))]
pub(crate) use seams::set_write_failure;

#[cfg(all(test, feature = "c-backend"))]
pub(crate) unsafe fn fail_publication(endpoint: *mut std::ffi::c_void) {
    set_write_failure(libc::ENOSPC);
    // SAFETY: the test supplies an endpoint created by the IPC constructor.
    let listener = native::cbm_daemon_ipc_listen(unsafe {
        endpoint.cast::<endpoint::Endpoint>().as_ref()
    });
    set_write_failure(0);
    assert!(listener.is_none());
}

#[cfg(all(test, feature = "c-backend"))]
pub(crate) unsafe fn test_listener(
    endpoint: *mut std::ffi::c_void,
) -> *mut std::ffi::c_void {
    // SAFETY: caller supplies a live IPC endpoint and owns the listener.
    let ep = unsafe { endpoint.cast::<endpoint::Endpoint>().as_ref() };
    Box::into_raw(native::cbm_daemon_ipc_listen(ep).unwrap()).cast()
}
