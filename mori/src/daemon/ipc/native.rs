//! The C interface in ipc.h and ipc_internal.h, and the frame codec in daemon.h.
//!
//! Handles are boxes that C holds as opaque pointers. An optional reference
//! or box parameter is null when C passes NULL. Tri-state results are 1, 0
//! or -1 as in [`Attempt`].

use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::{ptr, slice};

use super::connection::Connection;
use super::diagnostics::{self, ListenFailure};
use super::endpoint::Endpoint;
use super::locks::{
    self, LifetimeReservation, LocalTransition, ParticipantGuard, StartupLock,
};
use super::publication::{self, Listener};
use super::sys::{self, Attempt, Refused, code};
use super::{
    FRAME_HEADER_SIZE, FrameHeader, FrameKind, MAX_FRAME_PAYLOAD, private_dir,
};
use crate::ffi_output;

// `cbm_private_file_lock_status_t` in foundation/private_file_lock.h.
const LOCK_OK: c_int = 0;
const LOCK_UNSAFE: c_int = 2;
const LOCK_IO: c_int = 3;

unsafe extern "C" {
    fn cbm_private_lock_directory_adopt_posix(
        fd: c_int,
        path: *const c_char,
        out: *mut *mut c_void,
    ) -> c_int;
}

/// Borrows an optional C string.
///
/// # Safety
/// `text` is null or a C string that outlives the result.
unsafe fn text<'a>(text: *const c_char) -> Option<&'a CStr> {
    // SAFETY: the caller's contract.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

type Handle<T> = Option<Box<T>>;

/// Fills an output slot, which C may not have initialized.
///
/// # Safety
/// `out` is null or writable. An old handle in it is overwritten, not freed.
unsafe fn fill<T>(out: *mut T, value: T) {
    // SAFETY: the caller's contract.
    unsafe {
        out.write(value);
        ffi_output::written(out, 1);
    }
}

/// Runs a nonblocking step for `endpoint` and hands its result to C.
///
/// # Safety
/// `out` is null or writable, as for [`fill`].
unsafe fn acquire<'a, T>(
    endpoint: Option<&'a Endpoint>,
    out: *mut Handle<T>,
    try_acquire: impl FnOnce(&'a Endpoint) -> Attempt<T>,
) -> c_int {
    if out.is_null() {
        return -1;
    }
    let attempt = endpoint.ok_or(Refused).and_then(try_acquire);
    let result = code(&attempt);
    // SAFETY: the caller's contract.
    unsafe { fill(out, attempt.ok().flatten().map(Box::new)) };
    result
}

fn code_for<'a>(
    endpoint: Option<&'a Endpoint>,
    probe: impl FnOnce(&'a Endpoint) -> Attempt<()>,
) -> c_int {
    code(&endpoint.ok_or(Refused).and_then(probe))
}

/// Drops the handle in `slot` if `is_own` allows it, and reports whether the
/// slot is now empty. A handle inherited across fork stays, because its locks
/// belong to the parent.
fn release<T>(
    slot: Option<&mut Handle<T>>,
    is_own: impl FnOnce(&T) -> bool,
) -> bool {
    let Some(slot) = slot else {
        return false;
    };
    if slot.as_deref().is_some_and(|handle| !is_own(handle)) {
        return false;
    }
    *slot = None;
    true
}

// Endpoint.

/// # Safety
/// Both strings are null or C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_endpoint_new(
    instance_key: *const c_char,
    runtime_parent: *const c_char,
) -> Handle<Endpoint> {
    // SAFETY: the caller's contract.
    let (key, parent) = unsafe { (text(instance_key), text(runtime_parent)) };
    Endpoint::new(key?, parent).map(Box::new)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_endpoint_free(_endpoint: Handle<Endpoint>) {}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_endpoint_address(
    endpoint: Option<&Endpoint>,
) -> *const c_char {
    endpoint.map_or(ptr::null(), |endpoint| ffi_output::c_str(&endpoint.address))
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_endpoint_runtime_dir(
    endpoint: Option<&Endpoint>,
) -> *const c_char {
    endpoint.map_or(ptr::null(), |endpoint| {
        ffi_output::c_str(&endpoint.runtime_dir)
    })
}

/// # Safety
/// `directory_out` is null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_private_lock_directory_new(
    endpoint: Option<&Endpoint>,
    directory_out: *mut *mut c_void,
) -> c_int {
    if directory_out.is_null() {
        return LOCK_UNSAFE;
    }
    // SAFETY: the caller's contract.
    unsafe { fill(directory_out, ptr::null_mut()) };
    let Some(endpoint) = endpoint.filter(|endpoint| endpoint.is_valid()) else {
        return LOCK_UNSAFE;
    };
    let Some(duplicate) = sys::duplicate(&endpoint.directory) else {
        return LOCK_IO;
    };
    // SAFETY: the descriptor is live, the path is a C string and the output
    // is writable.
    let status = unsafe {
        cbm_private_lock_directory_adopt_posix(
            duplicate.as_raw_fd(),
            ffi_output::c_str(&endpoint.runtime_dir),
            directory_out,
        )
    };
    if status == LOCK_OK {
        let _owned_by_directory = duplicate.into_raw_fd();
    }
    status
}

// Private directories and diagnostics.

/// # Safety
/// `directory_path` is null or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_private_directory_secure(
    directory_path: *const c_char,
) -> bool {
    // SAFETY: the caller's contract.
    let path = unsafe { text(directory_path) };
    private_dir::secure_private_directory(path.unwrap_or_default())
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_validation_detail() -> *const c_char {
    diagnostics::validation()
}

/// # Safety
/// `cache_root` is null or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_warn_if_network_cache_root(
    cache_root: *const c_char,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe { text(cache_root) }.is_some_and(diagnostics::warn_if_network_cache)
}

/// # Safety
/// `out` is null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_listen_failure_detail(
    out: *mut ListenFailure,
) -> bool {
    if out.is_null() {
        return false;
    }
    let (failure, recorded) = diagnostics::listen_failure();
    // SAFETY: the caller's contract.
    unsafe { fill(out, failure) };
    recorded
}

/// # Safety
/// Both strings are null or C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_private_log_open(
    directory_path: *const c_char,
    base_name: *const c_char,
    rotate_cap_bytes: usize,
) -> *mut libc::FILE {
    // SAFETY: the caller's contract.
    let paths = unsafe { text(directory_path).zip(text(base_name)) };
    paths
        .and_then(|(directory, name)| {
            private_dir::open_private_log(directory, name, rotate_cap_bytes)
        })
        .unwrap_or(ptr::null_mut())
}

// Locks.

/// # Safety
/// `reservation_out` is null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_lifetime_reservation_try_acquire(
    endpoint: Option<&Endpoint>,
    reservation_out: *mut Handle<LifetimeReservation>,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe {
        acquire(endpoint, reservation_out, LifetimeReservation::try_acquire)
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_lifetime_reservation_release(
    _reservation: Handle<LifetimeReservation>,
) {
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_lifetime_reservation_probe(
    endpoint: Option<&Endpoint>,
) -> c_int {
    code_for(endpoint, LifetimeReservation::probe)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_legacy_generation_probe(
    endpoint: Option<&Endpoint>,
) -> c_int {
    code_for(endpoint, locks::probe_legacy_generation)
}

/// # Safety
/// `lock_out` is null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_startup_lock_try_acquire(
    endpoint: Option<&Endpoint>,
    lock_out: *mut Handle<StartupLock>,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { acquire(endpoint, lock_out, StartupLock::try_acquire) }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_stale_generation_cleanup(
    endpoint: Option<&Endpoint>,
    startup_lock: Option<&StartupLock>,
) -> c_int {
    code_for(endpoint, |endpoint| {
        startup_lock.ok_or(Refused)?.clean_stale(endpoint)
    })
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_generation_probe_under_startup_lock(
    endpoint: Option<&Endpoint>,
    startup_lock: Option<&StartupLock>,
) -> c_int {
    code_for(endpoint, |endpoint| {
        startup_lock.ok_or(Refused)?.probe_generation(endpoint)
    })
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_startup_lock_prepare_handoff(
    lock: Option<&mut StartupLock>,
) -> bool {
    lock.is_some_and(StartupLock::prepare_handoff)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_startup_lock_release(
    lock_io: Option<&mut Handle<StartupLock>>,
) -> bool {
    release(lock_io, StartupLock::is_own)
}

/// # Safety
/// `guard_out` is null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_participant_guard_try_join(
    endpoint: Option<&Endpoint>,
    guard_out: *mut Handle<ParticipantGuard>,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { acquire(endpoint, guard_out, ParticipantGuard::try_join) }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_participant_guard_release(
    guard_io: Option<&mut Handle<ParticipantGuard>>,
) -> bool {
    release(guard_io, ParticipantGuard::is_own)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_participant_guard_touch(
    endpoint: Option<&Endpoint>,
    guard: Option<&ParticipantGuard>,
) -> c_int {
    match endpoint.zip(guard.filter(|guard| guard.is_own())) {
        Some((endpoint, guard)) => code(&guard.touch(&endpoint.directory)),
        None => 0,
    }
}

/// # Safety
/// `transition_out` is null or writable. The endpoint outlives the
/// transition.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_local_transition_try_acquire(
    endpoint: Option<&'static Endpoint>,
    transition_out: *mut Handle<LocalTransition<'static>>,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { acquire(endpoint, transition_out, LocalTransition::try_acquire) }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_local_transition_seal_legacy(
    transition: Option<&mut LocalTransition<'static>>,
) -> c_int {
    code(&transition.ok_or(Refused).and_then(LocalTransition::seal))
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_local_transition_begin_work(
    transition: Option<&mut LocalTransition<'static>>,
) -> bool {
    transition.is_some_and(LocalTransition::begin_work)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_local_transition_release(
    transition_io: Option<&mut Handle<LocalTransition<'static>>>,
) -> bool {
    release(transition_io, LocalTransition::is_own)
}

/// The header allows 0 for a busy gate. No release here can be busy.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_local_transition_try_release(
    transition_io: Option<&mut Handle<LocalTransition<'static>>>,
) -> c_int {
    if release(transition_io, LocalTransition::is_own) {
        1
    } else {
        -1
    }
}

// Listener and connections.

/// Takes every startup guard itself, then listens. Daemon hosts use
/// `cbm_daemon_ipc_listen_reserved`.
#[cfg(any(
    feature = "native-engine-test-seams",
    all(test, feature = "c-backend")
))]
#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_daemon_ipc_listen(
    endpoint: Option<&Endpoint>,
) -> Option<Box<Listener>> {
    let endpoint = endpoint?;
    // Released last, after everything below.
    let startup = StartupLock::try_acquire(endpoint).ok()??;
    startup.clean_stale(endpoint).ok()??;
    let participant = ParticipantGuard::try_join(endpoint).ok()??;
    let mut reservation =
        Some(Box::new(LifetimeReservation::try_acquire(endpoint).ok()??));
    let mut listener = publication::listen(Some(endpoint), &mut reservation)?;
    listener.participant = Some(participant);
    Some(Box::new(listener))
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_listen_reserved(
    endpoint: Option<&Endpoint>,
    reservation_io: Option<&mut Handle<LifetimeReservation>>,
) -> Handle<Listener> {
    publication::listen(endpoint, reservation_io.unwrap_or(&mut None))
        .map(Box::new)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_listener_close(listener: Handle<Listener>) {
    if let Some(listener) = listener {
        listener.close();
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_listener_touch(
    listener: Option<&Listener>,
    external_guard: Option<&ParticipantGuard>,
) -> c_int {
    listener.map_or(0, |listener| code(&listener.touch(external_guard)))
}

/// # Safety
/// `connection_out` is null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_accept(
    listener: Option<&Listener>,
    timeout_ms: u32,
    connection_out: *mut Handle<Connection>,
) -> c_int {
    if connection_out.is_null() {
        return -1;
    }
    // Empty while waiting, as another thread may look at the slot.
    // SAFETY: the caller's contract.
    unsafe { fill(connection_out, None) };
    let attempt = listener
        .ok_or(Refused)
        .and_then(|listener| listener.accept(timeout_ms));
    let result = code(&attempt);
    // SAFETY: the caller's contract.
    unsafe { fill(connection_out, attempt.ok().flatten().map(Box::new)) };
    result
}

// The package check verifies this transport entry point in the linked binary.
#[inline(never)]
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_connect(
    endpoint: Option<&Endpoint>,
    timeout_ms: u32,
) -> Handle<Connection> {
    Connection::connect(endpoint?, timeout_ms).map(Box::new)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_connection_close(_connection: Handle<Connection>) {}

/// Nothing to wait for: a closed stream socket still delivers what was sent.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_connection_drain(
    _connection: Option<&Connection>,
    _timeout_ms: u32,
) {
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_connection_interrupt(
    connection: Option<&Connection>,
) {
    if let Some(connection) = connection {
        connection.interrupt();
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_connection_peer_pid(
    connection: Option<&Connection>,
) -> u64 {
    connection.map_or(0, Connection::peer_pid)
}

fn frame_kind(kind: c_int) -> Option<FrameKind> {
    FrameKind::try_from(u8::try_from(kind).ok()?).ok()
}

/// # Safety
/// `payload` is null or readable for `length` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_send_frame(
    connection: Option<&Connection>,
    kind: c_int,
    flags: u16,
    payload: *const u8,
    length: u32,
) -> bool {
    let (Some(connection), Some(kind)) = (connection, frame_kind(kind)) else {
        return false;
    };
    let payload = match (length, payload.is_null()) {
        (0, _) => &[],
        (_, true) => return false,
        // SAFETY: the caller's contract.
        _ => unsafe { slice::from_raw_parts(payload, length as usize) },
    };
    connection.send(kind, flags, payload)
}

/// `cbm_daemon_frame_t` in daemon.h.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
struct NativeFrame {
    kind: c_int,
    flags: u16,
    length: u32,
}

/// # Safety
/// Both outputs are null or writable.
unsafe fn receive(
    connection: Option<&Connection>,
    timeout_ms: u32,
    max_length: u32,
    after_failed_send: bool,
    frame_out: *mut NativeFrame,
    payload_out: *mut *mut u8,
) -> c_int {
    if !payload_out.is_null() {
        // SAFETY: the caller's contract.
        unsafe { fill(payload_out, ptr::null_mut()) };
    }
    if frame_out.is_null() || payload_out.is_null() {
        return -1;
    }
    // SAFETY: the caller's contract.
    unsafe { fill(frame_out, NativeFrame::default()) };
    let attempt = connection.ok_or(Refused).and_then(|connection| {
        connection.receive(timeout_ms, max_length, after_failed_send)
    });
    let result = code(&attempt);
    if let Ok(Some(frame)) = attempt {
        let header = frame.header;
        let payload = frame.payload.into_raw();
        // SAFETY: the caller's contract. The payload holds `length` bytes
        // that were all received.
        unsafe {
            ffi_output::written(payload, header.length as usize);
            fill(payload_out, payload);
            fill(
                frame_out,
                NativeFrame {
                    kind: header.kind as c_int,
                    flags: header.flags,
                    length: header.length,
                },
            );
        }
    }
    result
}

/// # Safety
/// Both outputs are null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_receive_frame(
    connection: Option<&Connection>,
    timeout_ms: u32,
    frame_out: *mut NativeFrame,
    payload_out: *mut *mut u8,
) -> c_int {
    let max = MAX_FRAME_PAYLOAD;
    // SAFETY: the caller's contract.
    unsafe {
        receive(connection, timeout_ms, max, false, frame_out, payload_out)
    }
}

/// # Safety
/// Both outputs are null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_receive_frame_bounded(
    connection: Option<&Connection>,
    timeout_ms: u32,
    max: u32,
    frame_out: *mut NativeFrame,
    payload_out: *mut *mut u8,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe {
        receive(connection, timeout_ms, max, false, frame_out, payload_out)
    }
}

/// # Safety
/// Both outputs are null or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_receive_frame_after_failed_send(
    connection: Option<&Connection>,
    timeout_ms: u32,
    max: u32,
    frame_out: *mut NativeFrame,
    payload_out: *mut *mut u8,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { receive(connection, timeout_ms, max, true, frame_out, payload_out) }
}

// The frame header codec in daemon.h.

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_frame_header_encode(
    out: *mut [u8; FRAME_HEADER_SIZE],
    kind: c_int,
    flags: u16,
    length: u32,
) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(kind) = frame_kind(kind) else {
        return false;
    };
    let Some(header) = (FrameHeader {
        kind,
        flags,
        length,
    })
    .encode() else {
        return false;
    };
    // SAFETY: C supplies writable space for one header.
    unsafe { crate::ffi_output::write(out, header) };
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_frame_header_decode(
    header: *const [u8; FRAME_HEADER_SIZE],
    out: *mut NativeFrame,
) -> bool {
    if header.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: C supplies a complete initialized header.
    let Some(frame) =
        FrameHeader::decode(unsafe { &*header }, MAX_FRAME_PAYLOAD)
    else {
        return false;
    };
    let frame = NativeFrame {
        kind: c_int::from(frame.kind as u8),
        flags: frame.flags,
        length: frame.length,
    };
    // SAFETY: C supplies a writable frame.
    unsafe { crate::ffi_output::write(out, frame) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_adapter_rejects_kind_and_length_without_publishing_outputs() {
        let mut wire = [0xaa; FRAME_HEADER_SIZE];
        let untouched = NativeFrame {
            kind: 0xaa,
            flags: 0xbbbb,
            length: 0xcccc_cccc,
        };
        let mut frame = untouched;
        // SAFETY: All pointers refer to initialized locals with the declared layout.
        unsafe {
            assert!(!cbm_daemon_frame_header_encode(&mut wire, 257, 0, 3));
            assert_eq!(wire, [0xaa; FRAME_HEADER_SIZE]);
            assert!(!cbm_daemon_frame_header_decode(&wire, &mut frame));
            assert_eq!(frame, untouched);
            assert!(cbm_daemon_frame_header_encode(&mut wire, 1, 0x1234, 3));
            assert!(cbm_daemon_frame_header_decode(&wire, &mut frame));
        }
        let expected = NativeFrame {
            kind: 1,
            flags: 0x1234,
            length: 3,
        };
        assert_eq!(frame, expected);
    }

    #[test]
    fn frame_header_rejects_wrong_protocol_and_oversize() {
        let mut header = [0; FRAME_HEADER_SIZE];
        let mut frame = NativeFrame {
            kind: 0,
            flags: 0,
            length: 0,
        };
        let request = FrameKind::Request as c_int;
        // SAFETY: header and frame are complete objects, or the output is null.
        unsafe {
            assert!(cbm_daemon_frame_header_encode(
                &mut header,
                request,
                0,
                1234
            ));
            assert!(cbm_daemon_frame_header_decode(&header, &mut frame));
            assert_eq!(
                (frame.kind, frame.flags, frame.length),
                (request, 0, 1234)
            );
            header[4] += 1;
            assert!(!cbm_daemon_frame_header_decode(&header, &mut frame));
            assert!(!cbm_daemon_frame_header_decode(&header, ptr::null_mut()));
            assert!(!cbm_daemon_frame_header_encode(
                &mut header,
                request,
                0,
                MAX_FRAME_PAYLOAD + 1
            ));
        }
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "endpoint_test.rs"]
mod endpoint_test;

#[cfg(all(test, feature = "c-backend"))]
#[path = "transport_test.rs"]
mod transport_test;

#[cfg(all(test, feature = "c-backend"))]
#[path = "transition_test.rs"]
mod transition_test;

#[cfg(all(test, feature = "c-backend"))]
#[path = "process_test.rs"]
mod process_test;

#[cfg(all(test, feature = "c-backend"))]
#[path = "recovery_test.rs"]
mod recovery_test;

#[cfg(all(test, feature = "c-backend"))]
#[path = "private_test.rs"]
mod private_test;

#[cfg(all(test, feature = "c-backend", target_os = "macos"))]
#[path = "acl_test.rs"]
mod acl_test;
