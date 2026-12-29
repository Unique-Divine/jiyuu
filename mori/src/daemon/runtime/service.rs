//! The accept loop, client admission and shutdown of the daemon service.

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::client::hello_request;
use super::native::{
    self, Callbacks, Connection, Coordinator, Identity, LOG_ERROR, LOG_INFO,
    Listener, ParticipantGuard, Reservation, ServiceConfig, Thread,
    WAIT_FOREVER, deadline_after, lock, log, now_ms, wait_tick,
};
use super::seams::{self, HelloPoint, hello_point};
use super::wire::{BUILD_CAP, VERSION_CAP};
use super::worker::{Worker, rejection};

const MAX_CLIENTS: u32 = 64;
const ACCEPT_POLL_MS: u32 = 20;
const LOG_PATH_CAP: usize = 4096;
const COORDINATOR_STOPPING: u32 = 2;

/// Matches cbm_daemon_runtime_service_state_t.
#[derive(Clone, Copy, PartialEq)]
#[repr(u32)]
pub enum Phase {
    Running = 2,
    Stopping = 3,
    Exited = 4,
}

/// The part of a connection that its worker, its request thread and the
/// service share.
pub struct Peer {
    pub connection: Connection,
    pub process_id: u64,
    /// Keeps response frames whole.
    pub send: Mutex<()>,
    pub disconnecting: AtomicBool,
}

/// One accepted connection. The accept loop frees the slot after it joins the
/// worker thread.
#[derive(Default)]
pub struct Slot {
    in_use: bool,
    /// Set by the worker as its last action.
    done: bool,
    thread: Option<Thread>,
    /// None after the worker closed the connection.
    pub peer: Option<Arc<Peer>>,
    client_id: u64,
    /// Passed HELLO and holds a coordinator client.
    pub admitted: bool,
    /// The application session opened, so this client keeps the daemon alive.
    pub committed: bool,
    /// Shutdown waits for this worker's last answer instead of interrupting it.
    pub final_response_inflight: bool,
}

pub struct State {
    pub phase: Phase,
    /// Zero while running.
    stop_deadline_ms: u64,
    emergency_stop: bool,
    pub activation_shutdown_requested: bool,
    pub activation_response_inflight: bool,
    pub active_connections: usize,
    pub committed_clients: usize,
    admitted_total: u64,
    /// Zero when no linger is armed.
    linger_deadline_ms: u64,
    pub slots: Vec<Slot>,
}

impl State {
    pub fn begin_stopping(
        &mut self,
        deadline_ms: u64,
        emergency: bool,
        reason: &CStr,
    ) {
        match self.phase {
            Phase::Running => {
                self.phase = Phase::Stopping;
                self.stop_deadline_ms = deadline_ms;
                // Several events can stop the daemon. Name the one that did.
                log(
                    LOG_INFO,
                    c"daemon.runtime_stopping",
                    &[(c"reason", reason)],
                );
            }
            Phase::Stopping
                if self.stop_deadline_ms == 0
                    || deadline_ms < self.stop_deadline_ms =>
            {
                self.stop_deadline_ms = deadline_ms;
            }
            _ => {}
        }
        self.emergency_stop |= emergency;
    }

    /// Whether another connection was accepted but has not passed HELLO. A
    /// session that is still opening does not count: it must not keep a daemon
    /// alive after the last committed client leaves.
    fn pending_hello(&self, except: Option<usize>) -> bool {
        self.slots.iter().enumerate().any(|(index, slot)| {
            Some(index) != except
                && slot.in_use
                && !slot.admitted
                && slot.peer.as_ref().is_some_and(|peer| {
                    !peer.disconnecting.load(Ordering::Acquire)
                })
        })
    }

    /// Process IDs of committed clients other than the asking connection.
    pub fn client_pids(&self, except: usize) -> impl Iterator<Item = u64> {
        self.slots
            .iter()
            .enumerate()
            .filter(move |(index, slot)| *index != except && slot.committed)
            .filter_map(|(_, slot)| Some(slot.peer.as_ref()?.process_id))
    }
}

/// Owned by the C handle and by every daemon thread.
pub struct Service {
    pub state: Mutex<State>,
    accept_done: AtomicBool,
    pub coordinator: *mut Coordinator,
    pub version: CString,
    pub build: CString,
    /// Empty when unknown.
    pub cache: CString,
    protocol: u32,
    pub conflict_log_path: CString,
    pub conflict_log_cap: usize,
    pub request_timeout_ms: u32,
    pub shutdown_timeout_ms: u32,
    pub application: Option<Callbacks>,
    pub permanent: bool,
}

// SAFETY: The coordinator locks itself, and C declares the application
// callbacks thread-safe.
unsafe impl Send for Service {}
unsafe impl Sync for Service {}

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: The last owner is gone, so no thread uses the handle.
        unsafe { native::cbm_daemon_coordinator_free(self.coordinator) };
    }
}

impl Service {
    /// Borrows the texts of this service.
    pub fn identity(&self) -> Identity {
        Identity {
            semantic_version: self.version.as_ptr(),
            build_fingerprint: self.build.as_ptr(),
            cache_fingerprint: self.cache.as_ptr(),
            protocol_abi: self.protocol,
        }
    }

    fn begin_stopping(&self, timeout_ms: u32, emergency: bool, reason: &CStr) {
        let deadline = deadline_after(timeout_ms);
        lock(&self.state).begin_stopping(deadline, emergency, reason);
    }

    /// Interrupts connections so their workers finish. The connection that
    /// accepted a stop or activation request passes itself as `owner`, and
    /// nobody else interrupts anything until its answer is out.
    pub fn interrupt_connections(&self, owner: Option<usize>) {
        let now = now_ms();
        let state = lock(&self.state);
        if state.activation_response_inflight && owner.is_none() {
            return;
        }
        let force = owner.is_some()
            || state.emergency_stop
            || (state.stop_deadline_ms != 0 && now >= state.stop_deadline_ms);
        for (index, slot) in state.slots.iter().enumerate() {
            if let Some(peer) = &slot.peer
                && Some(index) != owner
                && (force || !slot.final_response_inflight)
            {
                peer.connection.interrupt();
            }
        }
    }

    pub fn is_running(&self) -> bool {
        lock(&self.state).phase == Phase::Running
    }

    /// Registers a client that passed HELLO.
    pub fn admit(&self, index: usize) -> Option<u64> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Running {
            return None;
        }
        // SAFETY: The coordinator lives as long as the service.
        let client_id = unsafe {
            native::cbm_daemon_client_connected(self.coordinator, now_ms())
        };
        if client_id == 0 {
            return None;
        }
        state.slots[index].client_id = client_id;
        state.slots[index].admitted = true;
        state.admitted_total += 1;
        Some(client_id)
    }

    /// Counts an admitted client whose application session is open. Fails when
    /// the daemon began stopping meanwhile.
    pub fn commit(&self, index: usize) -> bool {
        {
            let mut state = lock(&self.state);
            let slot = &state.slots[index];
            if state.phase != Phase::Running || !slot.admitted || slot.committed
            {
                return false;
            }
            state.slots[index].committed = true;
            state.committed_clients += 1;
            state.linger_deadline_ms = 0;
        }
        self.set_linger(false);
        true
    }

    fn set_linger(&self, linger: bool) {
        // SAFETY: The coordinator lives as long as the service.
        unsafe {
            native::cbm_daemon_coordinator_set_linger(self.coordinator, linger);
        }
    }

    /// Releases a connection's client. `cancel_session` runs after the
    /// coordinator let go of an admitted client. Repeated calls do nothing.
    pub fn release_client(
        &self,
        index: usize,
        peer: &Peer,
        cancel_session: impl FnOnce(),
    ) {
        let shutdown_deadline = deadline_after(self.shutdown_timeout_ms);
        peer.disconnecting.store(true, Ordering::Release);
        let mut linger = None;
        let client_id = {
            let mut state = lock(&self.state);
            let slot = &mut state.slots[index];
            let client_id = slot.admitted.then_some(slot.client_id);
            slot.admitted = false;
            if std::mem::take(&mut slot.committed) {
                state.committed_clients =
                    state.committed_clients.saturating_sub(1);
                if state.committed_clients == 0 && !self.permanent {
                    // Another client may be mid-HELLO. Stopping now would drop
                    // it and make it start a new daemon, so wait a bounded
                    // time for it to commit.
                    let pending = state.pending_hello(Some(index));
                    linger = Some(pending);
                    if pending {
                        state.linger_deadline_ms =
                            deadline_after(seams::ephemeral_linger_ms());
                    } else {
                        state.linger_deadline_ms = 0;
                        state.begin_stopping(
                            shutdown_deadline,
                            false,
                            c"last_committed_client_disconnected",
                        );
                    }
                }
            }
            client_id
        };
        let Some(client_id) = client_id else {
            return;
        };
        // The coordinator stops itself when its last client leaves, so it has
        // to know about the linger first.
        if let Some(linger) = linger {
            self.set_linger(linger);
        }
        // SAFETY: The coordinator lives as long as the service.
        unsafe {
            native::cbm_daemon_client_disconnected(
                self.coordinator,
                client_id,
                now_ms(),
            );
        }
        cancel_session();
        // SAFETY: As above.
        if unsafe { native::cbm_daemon_coordinator_state(self.coordinator) }
            == COORDINATOR_STOPPING
        {
            self.begin_stopping(
                self.shutdown_timeout_ms,
                false,
                c"coordinator_stopping",
            );
        }
    }

    pub fn set_final_response(&self, index: usize, inflight: bool) {
        lock(&self.state).slots[index].final_response_inflight = inflight;
    }

    /// Closes the connection and marks its slot for the accept loop to reap.
    pub fn finish_connection(&self, index: usize) {
        let mut state = lock(&self.state);
        if let Some(peer) = state.slots[index].peer.take() {
            // Interrupts happen under this lock and only through the slot, so
            // none can reach the closed connection.
            peer.connection.close();
        }
        state.active_connections = state.active_connections.saturating_sub(1);
        state.slots[index].done = true;
    }

    /// Stops a lingering daemon once the pending client is gone or its time is
    /// up.
    fn reconcile_lifetime(&self) {
        {
            let mut state = lock(&self.state);
            if state.phase != Phase::Running
                || self.permanent
                || state.committed_clients != 0
                || state.linger_deadline_ms == 0
            {
                return;
            }
            let drained = !state.pending_hello(None);
            if !drained && now_ms() < state.linger_deadline_ms {
                return;
            }
            state.linger_deadline_ms = 0;
            state.begin_stopping(
                deadline_after(self.shutdown_timeout_ms),
                false,
                if drained {
                    c"ephemeral_peer_drained"
                } else {
                    c"ephemeral_linger_expired"
                },
            );
        }
        self.set_linger(false);
    }

    fn reap_workers(&self) {
        let count = lock(&self.state).slots.len();
        for index in 0..count {
            let thread = {
                let mut state = lock(&self.state);
                let slot = &mut state.slots[index];
                if slot.done { slot.thread.take() } else { None }
            };
            let Some(mut thread) = thread else {
                continue;
            };
            let slot = if thread.join() {
                Slot::default()
            } else {
                Slot {
                    in_use: true,
                    done: true,
                    thread: Some(thread),
                    ..Slot::default()
                }
            };
            lock(&self.state).slots[index] = slot;
        }
    }

    fn accept(self: &Arc<Self>, connection: Connection) {
        let process_id = connection.peer_pid();
        if process_id == 0 {
            connection.close();
            return;
        }
        let running = {
            let mut state = lock(&self.state);
            let running = state.phase == Phase::Running;
            let free = state.slots.iter().position(|slot| !slot.in_use);
            let full = state.active_connections >= state.slots.len();
            if let Some(index) = free.filter(|_| running && !full) {
                let peer = Arc::new(Peer {
                    connection,
                    process_id,
                    send: Mutex::new(()),
                    disconnecting: AtomicBool::new(false),
                });
                let worker = Worker::new(self.clone(), index, peer.clone());
                // The worker blocks on the state lock until its slot is ready.
                if let Some(thread) = Thread::spawn(move || worker.run()) {
                    state.slots[index] = Slot {
                        in_use: true,
                        thread: Some(thread),
                        peer: Some(peer),
                        ..Slot::default()
                    };
                    state.active_connections += 1;
                    return;
                }
            }
            running
        };
        let reason = if running {
            c"CBM daemon connection capacity reached"
        } else {
            c"CBM daemon is stopping"
        };
        // This answers without reading the HELLO, which may not even have been
        // sent. The client reads it after its failed send.
        hello_point(HelloPoint::DaemonRejecting);
        rejection(reason).send(connection);
        connection.drain(seams::reject_drain_timeout_ms());
        connection.close();
        hello_point(HelloPoint::DaemonRejected);
    }

    fn try_exit(&self) -> bool {
        let now = now_ms();
        let mut state = lock(&self.state);
        if state.phase != Phase::Stopping || state.active_connections != 0 {
            return false;
        }
        // SAFETY: The coordinator lives as long as the service.
        let drained = unsafe {
            native::cbm_daemon_should_exit(self.coordinator, now)
                // Without a last client to leave, the coordinator never stops
                // itself. Admission is closed, so having none is enough.
                || (state.activation_shutdown_requested
                    && native::cbm_daemon_active_clients(self.coordinator) == 0)
        };
        let expired =
            state.stop_deadline_ms != 0 && now >= state.stop_deadline_ms;
        if !(drained || expired || state.emergency_stop) {
            return false;
        }
        state.phase = Phase::Exited;
        true
    }

    /// Runs the accept thread until the service exits.
    ///
    /// # Safety
    ///
    /// `listener` stays open until this thread is joined.
    unsafe fn accept_loop(self: &Arc<Self>, listener: *mut Listener) {
        loop {
            self.reap_workers();
            let phase = lock(&self.state).phase;
            match phase {
                Phase::Exited => break,
                Phase::Stopping => {
                    self.interrupt_connections(None);
                    if self.try_exit() {
                        break;
                    }
                    wait_tick(deadline_after(1));
                }
                Phase::Running => {
                    self.reconcile_lifetime();
                    // SAFETY: The caller keeps the listener open.
                    match unsafe { Connection::accept(listener, ACCEPT_POLL_MS) }
                    {
                        Ok(Some(connection)) => self.accept(connection),
                        Ok(None) => {}
                        // The transport reports a refused peer and a listener
                        // error alike. Retry, so that one hostile peer cannot
                        // stop the daemon.
                        Err(()) => wait_tick(deadline_after(1)),
                    }
                }
            }
        }
        self.reap_workers();
        self.accept_done.store(true, Ordering::Release);
    }

    fn wait_exited(&self, timeout_ms: u32) -> bool {
        wait_until(timeout_ms, || {
            lock(&self.state).phase == Phase::Exited
                && self.accept_done.load(Ordering::Acquire)
        })
    }
}

fn wait_until(timeout_ms: u32, ready: impl Fn() -> bool) -> bool {
    let deadline = deadline_after(timeout_ms);
    while !ready() {
        if now_ms() >= deadline {
            return false;
        }
        wait_tick(deadline);
    }
    true
}

/// The service as C owns it. Only the owning thread touches the listener, the
/// guard and the accept thread.
pub struct Handle {
    service: Arc<Service>,
    listener: *mut Listener,
    accept_thread: Option<Thread>,
    /// Held only by a service from cbm_daemon_runtime_service_start.
    participant_guard: *mut ParticipantGuard,
}

struct SendListener(*mut Listener);
// SAFETY: The accept thread is the only one to accept, and C documents
// listener_touch as safe beside it.
unsafe impl Send for SendListener {}

fn start_failed(stage: &CStr) {
    log(
        LOG_ERROR,
        c"daemon.runtime.start_failed",
        &[(c"stage", stage)],
    );
}

/// Copies a C string that ends within `capacity` bytes.
///
/// # Safety
///
/// `value` is null or readable up to its terminator or `capacity`.
unsafe fn bounded_copy(
    value: *const c_char,
    capacity: usize,
) -> Option<CString> {
    if value.is_null() || unsafe { libc::strnlen(value, capacity) } == capacity {
        return None;
    }
    // SAFETY: strnlen found the terminator.
    Some(unsafe { CStr::from_ptr(value) }.to_owned())
}

/// Returns `None` when only some callbacks are set.
fn callbacks(config: &ServiceConfig) -> Option<Option<Callbacks>> {
    let raw = &config.application;
    match (
        raw.session_open,
        raw.request,
        raw.request_cancel,
        raw.session_cancel,
        raw.session_close,
    ) {
        (None, None, None, None, None) => Some(None),
        (
            Some(session_open),
            Some(request),
            Some(request_cancel),
            Some(session_cancel),
            Some(session_close),
        ) => Some(Some(Callbacks {
            context: raw.context,
            session_open,
            request,
            request_cancel,
            session_cancel,
            session_close,
        })),
        _ => None,
    }
}

fn finite(timeout_ms: u32) -> bool {
    timeout_ms != 0 && timeout_ms != WAIT_FOREVER
}

unsafe fn start(
    config: *const ServiceConfig,
    reservation: *mut *mut Reservation,
) -> Result<Handle, &'static CStr> {
    const INVALID: &CStr = c"config_validation";
    // SAFETY: C lends the config, everything it points to, and the reservation
    // slot for the call.
    unsafe {
        let config = config.as_ref().ok_or(INVALID)?;
        if reservation.is_null()
            || (*reservation).is_null()
            || config.endpoint.is_null()
            || config.conflict_log_path.is_null()
            || config.conflict_log_cap_bytes == 0
            || !(1..=MAX_CLIENTS).contains(&config.max_clients)
            || config.lease_timeout_ms == 0
            || !finite(config.request_timeout_ms)
            || !finite(config.shutdown_timeout_ms)
            || hello_request(Some(&config.identity)).is_none()
        {
            return Err(INVALID);
        }
        let application = callbacks(config).ok_or(INVALID)?;
        // Status and conflicts name this build, so it must be the real one.
        let mut running = [0u8; BUILD_CAP];
        if !native::cbm_daemon_runtime_process_build_fingerprint(
            std::process::id().into(),
            running.as_mut_ptr().cast(),
        ) || CStr::from_bytes_until_nul(&running)
            != Ok(CStr::from_ptr(config.identity.build_fingerprint))
        {
            return Err(c"active_image_identity");
        }
        // From here on, dropping the service releases what it holds.
        let mut service = Service {
            state: Mutex::new(State {
                phase: Phase::Running,
                stop_deadline_ms: 0,
                emergency_stop: false,
                activation_shutdown_requested: false,
                activation_response_inflight: false,
                active_connections: 0,
                committed_clients: 0,
                admitted_total: 0,
                linger_deadline_ms: 0,
                slots: (0..config.max_clients)
                    .map(|_| Slot::default())
                    .collect(),
            }),
            accept_done: AtomicBool::new(false),
            coordinator: native::cbm_daemon_coordinator_new(
                config.lease_timeout_ms,
            ),
            version: CString::default(),
            build: CString::default(),
            cache: CString::default(),
            protocol: config.identity.protocol_abi,
            conflict_log_path: CString::default(),
            conflict_log_cap: config.conflict_log_cap_bytes,
            request_timeout_ms: config.request_timeout_ms,
            shutdown_timeout_ms: config.shutdown_timeout_ms,
            application,
            permanent: config.permanent,
        };
        let (false, Some(version), Some(build), Some(path)) = (
            service.coordinator.is_null(),
            bounded_copy(config.identity.semantic_version, VERSION_CAP),
            bounded_copy(config.identity.build_fingerprint, BUILD_CAP),
            bounded_copy(config.conflict_log_path, LOG_PATH_CAP),
        ) else {
            return Err(c"service_initialization");
        };
        service.version = version;
        service.build = build;
        if !config.identity.cache_fingerprint.is_null() {
            // hello_request checked its length.
            service.cache =
                CStr::from_ptr(config.identity.cache_fingerprint).to_owned();
        }
        service.conflict_log_path = path;
        if config.permanent {
            native::cbm_daemon_coordinator_set_permanent(
                service.coordinator,
                true,
            );
        }
        let listener =
            native::cbm_daemon_ipc_listen_reserved(config.endpoint, reservation);
        if listener.is_null() {
            return Err(c"listener_handoff");
        }
        let service = Arc::new(service);
        let accepting = service.clone();
        let shared = SendListener(listener);
        let Some(accept_thread) = Thread::spawn(move || {
            let shared = shared;
            accepting.accept_loop(shared.0);
        }) else {
            native::cbm_daemon_ipc_listener_close(listener);
            return Err(c"accept_thread");
        };
        Ok(Handle {
            service,
            listener,
            accept_thread: Some(accept_thread),
            participant_guard: null_mut(),
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_service_start_reserved(
    config: *const ServiceConfig,
    reservation: *mut *mut Reservation,
) -> *mut Handle {
    // SAFETY: C lends both arguments for the call.
    match unsafe { start(config, reservation) } {
        Ok(handle) => Box::into_raw(Box::new(handle)),
        Err(stage) => {
            start_failed(stage);
            null_mut()
        }
    }
}

/// Retries a release until it clears the handle or time runs out.
fn release_within<T>(
    handle: &mut *mut T,
    timeout_ms: u32,
    release: unsafe extern "C" fn(*mut *mut T) -> bool,
) -> bool {
    let deadline = deadline_after(timeout_ms);
    while !handle.is_null() {
        // SAFETY: The handle is live, and release clears it once it is gone.
        unsafe { release(handle) };
        if handle.is_null() {
            break;
        }
        if now_ms() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

// C keeps a service from cbm_daemon_runtime_service_start_reserved valid for
// every call below, up to the service_free that returns true.

unsafe fn service<'a>(handle: *const Handle) -> Option<&'a Service> {
    // SAFETY: The handle is null or live.
    unsafe { handle.as_ref() }.map(|handle| &*handle.service)
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_state(
    handle: *const Handle,
) -> u32 {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }
        .map_or(Phase::Exited, |service| lock(&service.state).phase) as u32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_service_clients_admitted_total(
    handle: *const Handle,
) -> u64 {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }
        .map_or(0, |service| lock(&service.state).admitted_total)
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_active_clients(
    handle: *const Handle,
) -> usize {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }
        .map_or(0, |service| lock(&service.state).committed_clients)
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_active_connections(
    handle: *const Handle,
) -> usize {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }
        .map_or(0, |service| lock(&service.state).active_connections)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_service_touch_listener(
    handle: *const Handle,
) -> c_int {
    // SAFETY: The handle is null or live, and C calls this only from the
    // thread that stops and frees the service.
    unsafe {
        match handle.as_ref() {
            Some(handle) if !handle.listener.is_null() => {
                native::cbm_daemon_ipc_listener_touch(
                    handle.listener,
                    handle.participant_guard,
                )
            }
            _ => 0,
        }
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_reconcile_lifetime(
    handle: *const Handle,
) {
    // SAFETY: The handle is null or live.
    if let Some(service) = unsafe { service(handle) } {
        service.reconcile_lifetime();
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_client_process_id(
    handle: *const Handle,
    client_id: u64,
) -> u64 {
    // SAFETY: The handle is null or live.
    let Some(service) = (unsafe { service(handle) }) else {
        return 0;
    };
    lock(&service.state)
        .slots
        .iter()
        .find(|slot| slot.committed && slot.client_id == client_id)
        .and_then(|slot| Some(slot.peer.as_ref()?.process_id))
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_wait_for_clients(
    handle: *const Handle,
    expected: usize,
    timeout_ms: u32,
) -> bool {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }.is_some_and(|service| {
        wait_until(timeout_ms, || {
            lock(&service.state).committed_clients == expected
        })
    })
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_wait_for_connections(
    handle: *const Handle,
    expected: usize,
    timeout_ms: u32,
) -> bool {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }.is_some_and(|service| {
        wait_until(timeout_ms, || {
            lock(&service.state).active_connections == expected
        })
    })
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_wait_exited(
    handle: *const Handle,
    timeout_ms: u32,
) -> bool {
    // SAFETY: The handle is null or live.
    unsafe { service(handle) }
        .is_some_and(|service| service.wait_exited(timeout_ms))
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_stop(
    handle: *const Handle,
    timeout_ms: u32,
) -> bool {
    // SAFETY: The handle is null or live.
    let Some(service) = (unsafe { service(handle) }) else {
        return false;
    };
    if lock(&service.state).phase != Phase::Exited {
        service.begin_stopping(timeout_ms, true, c"service_stop");
        service.interrupt_connections(None);
    }
    service.wait_exited(timeout_ms)
}

impl Handle {
    /// Joins every thread and releases every claim. A failure keeps what is
    /// left, so the caller can retry.
    fn shut_down(&mut self) -> bool {
        if lock(&self.service.state).phase != Phase::Exited {
            return false;
        }
        if let Some(thread) = &mut self.accept_thread {
            if !thread.join() {
                return false;
            }
            self.accept_thread = None;
        }
        // The accept loop reaps finished workers on its way out. One that was
        // still running at the stop deadline is left.
        self.service.reap_workers();
        if lock(&self.service.state)
            .slots
            .iter()
            .any(|slot| slot.in_use)
        {
            return false;
        }
        // SAFETY: No thread uses the listener any more. Closing null does
        // nothing.
        unsafe { native::cbm_daemon_ipc_listener_close(self.listener) };
        self.listener = null_mut();
        release_within(
            &mut self.participant_guard,
            self.service.shutdown_timeout_ms,
            native::cbm_daemon_ipc_participant_guard_release,
        )
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_runtime_service_free(
    handle: *mut Handle,
) -> bool {
    // SAFETY: C owns the handle and calls this from one thread. A true result
    // ends its life.
    unsafe {
        if !handle.as_mut().is_some_and(Handle::shut_down) {
            return false;
        }
        drop(Box::from_raw(handle));
    }
    true
}

/// Starts a service that also takes the startup lock, participant guard and
/// reservation which the daemon host normally holds.
#[cfg(any(
    feature = "native-engine-test-seams",
    all(test, feature = "c-backend")
))]
pub(super) mod fixture {
    use super::*;
    use crate::daemon_runtime::native::{Endpoint, fail_stop};

    #[repr(C)]
    struct StartupLock {
        _opaque: [u8; 0],
    }

    // Bootstrap and host use opaque void pointers for these same IPC handles.
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        fn cbm_daemon_ipc_startup_lock_try_acquire(
            endpoint: *const Endpoint,
            lock: *mut *mut StartupLock,
        ) -> c_int;
        fn cbm_daemon_ipc_generation_probe_under_startup_lock(
            endpoint: *const Endpoint,
            lock: *const StartupLock,
        ) -> c_int;
        fn cbm_daemon_ipc_startup_lock_prepare_handoff(
            lock: *mut StartupLock,
        ) -> bool;
        fn cbm_daemon_ipc_startup_lock_release(
            lock: *mut *mut StartupLock,
        ) -> bool;
        fn cbm_daemon_ipc_participant_guard_try_join(
            endpoint: *const Endpoint,
            guard: *mut *mut ParticipantGuard,
        ) -> c_int;
        fn cbm_daemon_ipc_lifetime_reservation_try_acquire(
            endpoint: *const Endpoint,
            reservation: *mut *mut Reservation,
        ) -> c_int;
        fn cbm_daemon_ipc_lifetime_reservation_release(
            reservation: *mut Reservation,
        );
    }

    /// Runs with the startup lock held.
    unsafe fn start_guarded(
        config: *const ServiceConfig,
        startup: *mut StartupLock,
    ) -> *mut Handle {
        // SAFETY: The caller checked the config and holds the lock.
        unsafe {
            let endpoint = (*config).endpoint;
            if cbm_daemon_ipc_generation_probe_under_startup_lock(
                endpoint, startup,
            ) != 0
                || !cbm_daemon_ipc_startup_lock_prepare_handoff(startup)
            {
                return null_mut();
            }
            let mut guard = null_mut();
            if cbm_daemon_ipc_participant_guard_try_join(endpoint, &mut guard)
                != 1
            {
                return null_mut();
            }
            let mut reservation = null_mut();
            let mut handle = null_mut();
            if cbm_daemon_ipc_lifetime_reservation_try_acquire(
                endpoint,
                &mut reservation,
            ) == 1
            {
                handle = cbm_daemon_runtime_service_start_reserved(
                    config,
                    &mut reservation,
                );
                cbm_daemon_ipc_lifetime_reservation_release(reservation);
            }
            if let Some(handle) = handle.as_mut() {
                handle.participant_guard = guard;
            } else if !release_within(
                &mut guard,
                (*config).shutdown_timeout_ms,
                native::cbm_daemon_ipc_participant_guard_release,
            ) {
                // The caller gets no handle to retry with.
                fail_stop(c"participant_guard_cleanup");
            }
            handle
        }
    }

    #[unsafe(no_mangle)]
    pub(in crate::daemon_runtime) unsafe extern "C" fn cbm_daemon_runtime_service_start(
        config: *const ServiceConfig,
    ) -> *mut Handle {
        // SAFETY: C lends the config for the call.
        unsafe {
            let Some(settings) = config.as_ref() else {
                return null_mut();
            };
            let mut startup = null_mut();
            if settings.endpoint.is_null()
                || cbm_daemon_ipc_startup_lock_try_acquire(
                    settings.endpoint,
                    &mut startup,
                ) != 1
            {
                return null_mut();
            }
            let handle = start_guarded(config, startup);
            if !release_within(
                &mut startup,
                settings.shutdown_timeout_ms,
                cbm_daemon_ipc_startup_lock_release,
            ) {
                fail_stop(c"startup_lock_cleanup");
            }
            handle
        }
    }
}
