//! C types, callbacks and transport functions used by the daemon protocol.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{NonNull, null, null_mut};
use std::slice;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::wire::{self, BUILD_CAP, MESSAGE_CAP, VERSION_CAP};

pub const WAIT_FOREVER: u32 = u32::MAX;
pub const HELLO_INVALID: u32 = 0;
pub const HELLO_COMPATIBLE: u32 = 1;

macro_rules! opaque {
    ($($name:ident),+ $(,)?) => {
        $(#[repr(C)]
        pub struct $name {
            _opaque: [u8; 0],
        })+
    };
}

opaque!(
    Coordinator,
    Endpoint,
    IpcConnection,
    Listener,
    ParticipantGuard,
    PeerImages,
    Reservation,
);

/// Matches cbm_daemon_build_identity_t.
#[repr(C)]
pub struct Identity {
    pub semantic_version: *const c_char,
    pub build_fingerprint: *const c_char,
    pub cache_fingerprint: *const c_char,
    pub protocol_abi: u32,
    pub store_abi: u32,
    pub feature_abi: u32,
}

/// Matches cbm_daemon_conflict_t.
#[repr(C)]
pub struct Conflict {
    pub status: u32,
    pub active_version: [u8; VERSION_CAP],
    pub active_build: [u8; BUILD_CAP],
    pub requested_version: [u8; VERSION_CAP],
    pub requested_build: [u8; BUILD_CAP],
    pub active_cache: [u8; BUILD_CAP],
    pub requested_cache: [u8; BUILD_CAP],
}

impl Conflict {
    pub const EMPTY: Self = Self {
        status: 0,
        active_version: [0; VERSION_CAP],
        active_build: [0; BUILD_CAP],
        requested_version: [0; VERSION_CAP],
        requested_build: [0; BUILD_CAP],
        active_cache: [0; BUILD_CAP],
        requested_cache: [0; BUILD_CAP],
    };

    /// The canonical conflict text, or `None` for an incomplete record.
    pub fn message(&self) -> Option<[u8; MESSAGE_CAP]> {
        let mut out = [0; MESSAGE_CAP];
        // SAFETY: C reads the record and writes at most `out.len()` bytes.
        unsafe {
            cbm_daemon_conflict_format(self, out.as_mut_ptr().cast(), out.len())
        }
        .then_some(out)
    }
}

/// Compares two versions and builds. The result's status is INVALID when any
/// text breaks the service's rules.
///
/// # Safety
///
/// Each pointer is null or readable up to its terminator or field capacity.
pub unsafe fn compare(
    active_version: *const c_char,
    active_build: *const c_char,
    requested_version: *const c_char,
    requested_build: *const c_char,
) -> Conflict {
    let mut conflict = Conflict::EMPTY;
    // SAFETY: C checks each text within its capacity and fills the record.
    unsafe {
        mori_daemon_rendezvous_compare(
            active_version,
            active_build,
            requested_version,
            requested_build,
            &mut conflict,
        );
    }
    conflict
}

pub type Session = *mut c_void;

/// Matches cbm_daemon_runtime_application_callbacks_t.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawCallbacks {
    pub context: *mut c_void,
    pub session_open:
        Option<unsafe extern "C" fn(*mut c_void, u64, u64) -> Session>,
    pub request: Option<
        unsafe extern "C" fn(
            *mut c_void,
            Session,
            u64,
            *const u8,
            u32,
            *mut *mut u8,
            *mut u32,
        ) -> u32,
    >,
    pub request_cancel: Option<unsafe extern "C" fn(*mut c_void, Session, u64)>,
    pub session_cancel: Option<unsafe extern "C" fn(*mut c_void, Session)>,
    pub session_close: Option<unsafe extern "C" fn(*mut c_void, Session)>,
}

/// A complete set of application callbacks.
#[derive(Clone, Copy)]
pub struct Callbacks {
    pub context: *mut c_void,
    pub session_open: unsafe extern "C" fn(*mut c_void, u64, u64) -> Session,
    pub request: unsafe extern "C" fn(
        *mut c_void,
        Session,
        u64,
        *const u8,
        u32,
        *mut *mut u8,
        *mut u32,
    ) -> u32,
    pub request_cancel: unsafe extern "C" fn(*mut c_void, Session, u64),
    pub session_cancel: unsafe extern "C" fn(*mut c_void, Session),
    pub session_close: unsafe extern "C" fn(*mut c_void, Session),
}

/// Matches cbm_daemon_runtime_service_config_t.
#[repr(C)]
pub struct ServiceConfig {
    pub endpoint: *const Endpoint,
    pub identity: Identity,
    pub conflict_log_path: *const c_char,
    pub conflict_log_cap_bytes: usize,
    pub max_clients: u32,
    pub lease_timeout_ms: u64,
    pub request_timeout_ms: u32,
    pub shutdown_timeout_ms: u32,
    pub application: RawCallbacks,
    pub permanent: bool,
}

/// Matches cbm_daemon_frame_t.
#[repr(C)]
#[derive(Default)]
struct Frame {
    kind: u32,
    operation: u16,
    length: u32,
}

#[repr(C)]
struct NativeThread {
    handle: libc::pthread_t,
}

// The mori_daemon_* functions live in daemon/runtime.c, whose size checks match
// the ones below.
const _: () = {
    assert!(size_of::<Identity>() == 40);
    assert!(size_of::<Conflict>() == 392);
    assert!(size_of::<ServiceConfig>() == 144);
    assert!(size_of::<Frame>() == 12);
};

// The entry modules declare some of these with their own names for the same C
// types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_daemon_conflict_format(
        conflict: *const Conflict,
        out: *mut c_char,
        size: usize,
    ) -> bool;
    pub fn cbm_daemon_conflict_log_append(
        path: *const c_char,
        conflict: *const Conflict,
        cap: usize,
    ) -> bool;

    fn mori_daemon_rendezvous_compare(
        active_version: *const c_char,
        active_build: *const c_char,
        requested_version: *const c_char,
        requested_build: *const c_char,
        conflict: *mut Conflict,
    ) -> u32;
    pub fn mori_daemon_peer_images_new(
        build_fingerprint: *const c_char,
    ) -> *mut PeerImages;
    pub fn mori_daemon_peer_images_free(images: *mut PeerImages);
    pub fn mori_daemon_peer_image_admit(
        images: *mut PeerImages,
        process_id: u64,
        requested_build: *const c_char,
    ) -> bool;
    pub fn mori_daemon_peer_image_matches_claim(
        images: *mut PeerImages,
        process_id: u64,
        claimed_build: *const c_char,
    ) -> bool;

    pub fn cbm_daemon_coordinator_new(lease_timeout_ms: u64)
    -> *mut Coordinator;
    pub fn cbm_daemon_coordinator_free(coordinator: *mut Coordinator);
    pub fn cbm_daemon_coordinator_set_permanent(
        coordinator: *mut Coordinator,
        permanent: bool,
    );
    pub fn cbm_daemon_coordinator_set_linger(
        coordinator: *mut Coordinator,
        linger: bool,
    );
    pub fn cbm_daemon_coordinator_state(coordinator: *mut Coordinator) -> u32;
    pub fn cbm_daemon_client_connected(
        coordinator: *mut Coordinator,
        now_ms: u64,
    ) -> u64;
    pub fn cbm_daemon_client_disconnected(
        coordinator: *mut Coordinator,
        client_id: u64,
        now_ms: u64,
    ) -> bool;
    pub fn cbm_daemon_active_clients(coordinator: *mut Coordinator) -> usize;
    pub fn cbm_daemon_should_exit(
        coordinator: *mut Coordinator,
        now_ms: u64,
    ) -> bool;

    pub fn cbm_daemon_ipc_listen_reserved(
        endpoint: *const Endpoint,
        reservation: *mut *mut Reservation,
    ) -> *mut Listener;
    pub fn cbm_daemon_ipc_listener_close(listener: *mut Listener);
    pub fn cbm_daemon_ipc_listener_touch(
        listener: *mut Listener,
        guard: *mut ParticipantGuard,
    ) -> c_int;
    pub fn cbm_daemon_ipc_participant_guard_release(
        guard: *mut *mut ParticipantGuard,
    ) -> bool;
    fn cbm_daemon_ipc_accept(
        listener: *mut Listener,
        timeout_ms: u32,
        connection: *mut *mut IpcConnection,
    ) -> c_int;
    fn cbm_daemon_ipc_connect(
        endpoint: *const Endpoint,
        timeout_ms: u32,
    ) -> *mut IpcConnection;
    fn cbm_daemon_ipc_connection_close(connection: *mut IpcConnection);
    fn cbm_daemon_ipc_connection_drain(
        connection: *mut IpcConnection,
        timeout_ms: u32,
    );
    fn cbm_daemon_ipc_connection_interrupt(connection: *mut IpcConnection);
    fn cbm_daemon_ipc_connection_peer_pid(
        connection: *const IpcConnection,
    ) -> u64;
    fn cbm_daemon_ipc_send_frame(
        connection: *mut IpcConnection,
        kind: u32,
        operation: u16,
        payload: *const c_void,
        length: u32,
    ) -> bool;
    fn cbm_daemon_ipc_receive_frame(
        connection: *mut IpcConnection,
        timeout_ms: u32,
        frame: *mut Frame,
        payload: *mut *mut u8,
    ) -> c_int;
    fn cbm_daemon_ipc_receive_frame_bounded(
        connection: *mut IpcConnection,
        timeout_ms: u32,
        max_payload: u32,
        frame: *mut Frame,
        payload: *mut *mut u8,
    ) -> c_int;
    fn cbm_daemon_ipc_receive_frame_after_failed_send(
        connection: *mut IpcConnection,
        timeout_ms: u32,
        max_payload: u32,
        frame: *mut Frame,
        payload: *mut *mut u8,
    ) -> c_int;

    fn cbm_now_ms() -> u64;
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_thread_create(
        thread: *mut NativeThread,
        stack_size: usize,
        run: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        context: *mut c_void,
    ) -> c_int;
    fn cbm_thread_join(thread: *mut NativeThread) -> c_int;

    #[cfg_attr(target_vendor = "apple", link_name = "__stdoutp")]
    static stdout: *mut libc::FILE;
    #[cfg_attr(target_vendor = "apple", link_name = "__stderrp")]
    static stderr: *mut libc::FILE;
}

pub fn now_ms() -> u64 {
    // SAFETY: No arguments.
    unsafe { cbm_now_ms() }
}

pub fn deadline_after(timeout_ms: u32) -> u64 {
    now_ms().saturating_add(timeout_ms.into())
}

/// Sleeps one millisecond, or until the deadline when that is sooner.
pub fn wait_tick(deadline_ms: u64) {
    let remaining = deadline_ms.saturating_sub(now_ms());
    std::thread::sleep(Duration::from_millis(remaining.min(1)));
}

/// Every daemon thread and exported function is `extern "C"`, so a panic aborts
/// the process and poison never matters.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub const LOG_INFO: c_int = 1;
pub const LOG_ERROR: c_int = 3;

/// Writes one record with at most five fields.
pub fn log(level: c_int, message: &CStr, fields: &[(&CStr, &CStr)]) {
    debug_assert!(fields.len() <= 5);
    let mut args = [[null::<c_char>(); 2]; 5];
    for (slot, (key, value)) in args.iter_mut().zip(fields) {
        *slot = [key.as_ptr(), value.as_ptr()];
    }
    let [[a, b], [c, d], [e, f], [g, h], [i, j]] = args;
    // SAFETY: Every field is a live C string and the first null key ends the
    // list.
    unsafe {
        cbm_log(
            level,
            message.as_ptr(),
            a,
            b,
            c,
            d,
            e,
            f,
            g,
            h,
            i,
            j,
            null::<c_char>(),
        );
    }
}

pub fn decimal(value: impl ToString) -> CString {
    CString::new(value.to_string()).unwrap_or_default()
}

/// Ends the process so the kernel releases locks that cleanup could not.
pub fn fail_stop(component: &CStr) -> ! {
    log(
        LOG_ERROR,
        c"daemon.forced_shutdown",
        &[(c"component", component)],
    );
    // SAFETY: C owns both standard streams for the process lifetime.
    unsafe {
        libc::fflush(stdout);
        libc::fflush(stderr);
        libc::_exit(libc::EXIT_FAILURE)
    }
}

/// A buffer from C's malloc.
pub struct NativeBytes {
    ptr: *mut u8,
    length: usize,
}

impl NativeBytes {
    /// # Safety
    ///
    /// `ptr` is null or an owned malloc allocation of at least `length` bytes.
    pub unsafe fn from_raw(ptr: *mut u8, length: u32) -> Self {
        Self {
            ptr,
            length: if ptr.is_null() { 0 } else { length as usize },
        }
    }

    pub fn is_null(&self) -> bool {
        self.ptr.is_null()
    }

    pub fn as_slice(&self) -> &[u8] {
        if self.length == 0 {
            return &[];
        }
        // SAFETY: from_raw requires `length` initialized bytes.
        unsafe { slice::from_raw_parts(self.ptr, self.length) }
    }
}

impl Drop for NativeBytes {
    fn drop(&mut self) {
        // SAFETY: This value owns the allocation.
        unsafe { libc::free(self.ptr.cast()) };
    }
}

/// Copies bytes into a buffer that C frees with free(). Null when out of
/// memory.
pub fn native_copy(bytes: &[u8]) -> *mut u8 {
    // SAFETY: The allocation holds every copied byte.
    unsafe {
        let out = libc::malloc(bytes.len()).cast::<u8>();
        if !out.is_null() {
            out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        }
        out
    }
}

pub struct Received {
    /// 1 for a frame, 0 on timeout and -1 on a closed or broken stream.
    pub status: c_int,
    pub kind: u32,
    pub operation: u16,
    payload: NativeBytes,
}

impl Received {
    /// Stands in for the answer to a request that was never sent.
    pub fn none() -> Self {
        Self::read(|_, _| 0)
    }

    fn read(receive: impl FnOnce(*mut Frame, *mut *mut u8) -> c_int) -> Self {
        let mut frame = Frame::default();
        let mut payload = null_mut();
        let status = receive(&mut frame, &mut payload);
        Self {
            status,
            kind: frame.kind,
            operation: frame.operation,
            // SAFETY: The transport returns an owned payload of the framed
            // length, or null.
            payload: unsafe { NativeBytes::from_raw(payload, frame.length) },
        }
    }

    pub fn payload(&self) -> &[u8] {
        self.payload.as_slice()
    }

    /// The payload of a response to this operation.
    pub fn response(&self, operation: u16) -> Option<&[u8]> {
        (self.status == 1
            && self.kind == wire::RESPONSE
            && self.operation == operation)
            .then(|| self.payload())
    }
}

/// A connected socket. The owner calls close() once, after every other user is
/// done. The transport allows interrupt() from any thread, and one sender
/// beside one receiver.
#[derive(Clone, Copy)]
pub struct Connection(NonNull<IpcConnection>);

// SAFETY: See the type's contract.
unsafe impl Send for Connection {}
unsafe impl Sync for Connection {}

impl Connection {
    /// # Safety
    ///
    /// `endpoint` is a live endpoint.
    pub unsafe fn connect(
        endpoint: *const Endpoint,
        timeout_ms: u32,
    ) -> Option<Self> {
        NonNull::new(unsafe { cbm_daemon_ipc_connect(endpoint, timeout_ms) })
            .map(Self)
    }

    /// Returns `Ok(None)` on timeout and `Err` on a refused peer or a listener
    /// error.
    ///
    /// # Safety
    ///
    /// `listener` stays open for the call.
    pub unsafe fn accept(
        listener: *mut Listener,
        timeout_ms: u32,
    ) -> Result<Option<Self>, ()> {
        let mut connection = null_mut();
        let status = unsafe {
            cbm_daemon_ipc_accept(listener, timeout_ms, &mut connection)
        };
        match status {
            1 => Ok(NonNull::new(connection).map(Self)),
            status if status < 0 => Err(()),
            _ => Ok(None),
        }
    }

    pub fn close(self) {
        // SAFETY: The caller is the sole remaining user.
        unsafe { cbm_daemon_ipc_connection_close(self.0.as_ptr()) }
    }

    pub fn drain(self, timeout_ms: u32) {
        // SAFETY: The connection is open.
        unsafe { cbm_daemon_ipc_connection_drain(self.0.as_ptr(), timeout_ms) }
    }

    pub fn interrupt(self) {
        // SAFETY: The connection is open and interrupt is thread-safe.
        unsafe { cbm_daemon_ipc_connection_interrupt(self.0.as_ptr()) }
    }

    pub fn peer_pid(self) -> u64 {
        // SAFETY: The connection is open.
        unsafe { cbm_daemon_ipc_connection_peer_pid(self.0.as_ptr()) }
    }

    /// Sends one frame. Callers serialize senders on one connection.
    pub fn send(self, kind: u32, operation: u16, payload: &[u8]) -> bool {
        let Ok(length) = u32::try_from(payload.len()) else {
            return false;
        };
        let data = if payload.is_empty() {
            null()
        } else {
            payload.as_ptr()
        };
        // SAFETY: The connection is open and the payload outlives the call.
        unsafe {
            cbm_daemon_ipc_send_frame(
                self.0.as_ptr(),
                kind,
                operation,
                data.cast(),
                length,
            )
        }
    }

    pub fn receive(self, timeout_ms: u32) -> Received {
        // SAFETY: The connection is open and both outputs are writable.
        Received::read(|frame, payload| unsafe {
            cbm_daemon_ipc_receive_frame(
                self.0.as_ptr(),
                timeout_ms,
                frame,
                payload,
            )
        })
    }

    /// Refuses a longer payload before allocating it.
    pub fn receive_bounded(self, timeout_ms: u32, max: usize) -> Received {
        // SAFETY: As in receive().
        Received::read(|frame, payload| unsafe {
            cbm_daemon_ipc_receive_frame_bounded(
                self.0.as_ptr(),
                timeout_ms,
                max as u32,
                frame,
                payload,
            )
        })
    }

    /// Reads an answer the peer queued before closing. Valid only when the
    /// first send failed and nothing was read yet.
    pub fn receive_after_failed_send(
        self,
        timeout_ms: u32,
        max: usize,
    ) -> Received {
        // SAFETY: As in receive().
        Received::read(|frame, payload| unsafe {
            cbm_daemon_ipc_receive_frame_after_failed_send(
                self.0.as_ptr(),
                timeout_ms,
                max as u32,
                frame,
                payload,
            )
        })
    }
}

/// Every daemon protocol thread runs on this much stack.
const STACK_SIZE: usize = 256 * 1024;

pub struct Thread(NativeThread);

// SAFETY: pthread allows any thread to join, and join() takes &mut self.
unsafe impl Send for Thread {}

impl Thread {
    pub fn spawn<F: FnOnce() + Send + 'static>(run: F) -> Option<Self> {
        unsafe extern "C" fn enter<F: FnOnce()>(
            context: *mut c_void,
        ) -> *mut c_void {
            // SAFETY: spawn() passes ownership of this box to one thread.
            let run = unsafe { Box::from_raw(context.cast::<F>()) };
            run();
            null_mut()
        }
        let context = Box::into_raw(Box::new(run));
        // SAFETY: Zero is a valid placeholder for either pthread_t type.
        let mut thread = unsafe { std::mem::zeroed::<NativeThread>() };
        // SAFETY: `enter` receives the context exactly once.
        let created = unsafe {
            cbm_thread_create(
                &mut thread,
                STACK_SIZE,
                enter::<F>,
                context.cast(),
            )
        };
        if created != 0 {
            // SAFETY: No thread started, so the box is still owned here.
            drop(unsafe { Box::from_raw(context) });
            return None;
        }
        Some(Self(thread))
    }

    /// Waits for the thread to end. A failed join may be retried, and a
    /// successful one must not be repeated.
    pub fn join(&mut self) -> bool {
        // SAFETY: The handle names a started thread that was not joined.
        unsafe { cbm_thread_join(&mut self.0) == 0 }
    }
}
