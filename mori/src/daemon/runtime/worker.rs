//! The thread that serves one accepted connection, and the thread that runs
//! its current application request.

use std::ffi::CStr;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::native::{
    self, Callbacks, Conflict, Connection, HELLO_COMPATIBLE, HELLO_INVALID,
    LOG_ERROR, LOG_INFO, NativeBytes, Session, Thread, WAIT_FOREVER,
    deadline_after, decimal, fail_stop, lock, log, now_ms, wait_tick,
};
use super::seams;
use super::service::{Peer, Phase, Service, State};
use super::wire::{
    self, ActivationResponse, BUILD_CAP, Build, Clients, HelloResponse,
    MESSAGE_CAP, StatusResponse, StopResponse, VERSION_CAP, application, op,
};

const CONNECT_ACCEPTED: u32 = 1;
const CONNECT_CONFLICT: u32 = 2;
const CONNECT_REJECTED: u32 = 3;

/// How long a worker waits for its peer to read the last answer.
const DRAIN_TIMEOUT_MS: u32 = 2000;

const IMAGE_REJECTED: &CStr = c"CBM daemon rejected this client: \
    fingerprint_mismatch. The client binary must match the running daemon's \
    build; close CBM sessions (or run 'daemon stop') and retry with one \
    consistent install.";
const STOPPING: &CStr = c"CBM daemon is stopping";

impl HelloResponse {
    fn new(connect_status: u32, conflict: Conflict) -> Self {
        Self {
            connect_status,
            hello_status: conflict.status,
            client_id: 0,
            process_id: 0,
            conflict_status: conflict.status,
            active_version: conflict.active_version,
            active_build: conflict.active_build,
            requested_version: conflict.requested_version,
            requested_build: conflict.requested_build,
            message: [0; MESSAGE_CAP],
        }
    }

    pub fn send(&self, connection: Connection) -> bool {
        connection.send(wire::RESPONSE, op::HELLO, &self.encode())
    }
}

pub fn rejection(reason: &CStr) -> HelloResponse {
    let mut answer = HelloResponse::new(CONNECT_REJECTED, Conflict::EMPTY);
    answer.message =
        wire::text_field(reason.to_bytes()).unwrap_or([0; MESSAGE_CAP]);
    answer
}

/// An open application session. Its owner cancels it at most once and closes
/// it exactly once.
struct AppSession {
    callbacks: Callbacks,
    session: Session,
    cancelled: bool,
}

struct Request {
    token: u64,
    done: Arc<AtomicBool>,
    thread: Thread,
}

/// What the request thread needs.
struct RequestJob {
    callbacks: Callbacks,
    session: Session,
    token: u64,
    body: Vec<u8>,
    peer: Arc<Peer>,
    done: Arc<AtomicBool>,
}

// SAFETY: The worker joins the request thread before it closes the session,
// and C declares the callbacks callable from any thread.
unsafe impl Send for RequestJob {}

impl RequestJob {
    fn run(self) {
        let body = if self.body.is_empty() {
            null()
        } else {
            self.body.as_ptr()
        };
        let mut response = null_mut();
        let mut length = 0;
        // SAFETY: The session is open, the body outlives the call, and a
        // response is an owned malloc allocation.
        let (mut status, response) = unsafe {
            let status = (self.callbacks.request)(
                self.callbacks.context,
                self.session,
                self.token,
                body,
                self.body.len() as u32,
                &mut response,
                &mut length,
            );
            (status, NativeBytes::from_raw(response, length))
        };
        let known = matches!(
            status,
            application::OK
                | application::REJECTED
                | application::HANDLER_ERROR
                | application::CANCELLED
        );
        let sound = length as usize <= wire::APPLICATION_PAYLOAD_MAX
            && if status == application::OK {
                length == 0 || !response.is_null()
            } else {
                length == 0 && response.is_null()
            };
        let bytes = if known && sound {
            response.as_slice()
        } else {
            status = application::HANDLER_ERROR;
            &[]
        };
        // Set this before the answer leaves. A client may send its next
        // request as soon as it reads the answer, and that must not be BUSY.
        self.done.store(true, Ordering::Release);
        let sent = self.peer.respond(self.token, status, bytes, true);
        if !sent && !self.peer.disconnecting.load(Ordering::Acquire) {
            self.peer.connection.interrupt();
        }
    }
}

impl Peer {
    fn send_frame(&self, operation: u16, payload: &[u8]) -> bool {
        let _send = lock(&self.send);
        self.connection.send(wire::RESPONSE, operation, payload)
    }

    fn respond(
        &self,
        token: u64,
        status: u32,
        body: &[u8],
        skip_when_disconnecting: bool,
    ) -> bool {
        let Some(frame) = wire::encode_application_response(token, status, body)
        else {
            return false;
        };
        let _send = lock(&self.send);
        if skip_when_disconnecting && self.disconnecting.load(Ordering::Acquire)
        {
            return false;
        }
        self.connection
            .send(wire::RESPONSE, op::APPLICATION_REQUEST, &frame)
    }
}

pub struct Worker {
    service: Arc<Service>,
    index: usize,
    peer: Arc<Peer>,
    session: Option<AppSession>,
    request: Option<Request>,
    last_token: u64,
}

// SAFETY: One worker thread owns this value. See RequestJob for the session.
unsafe impl Send for Worker {}

impl Worker {
    pub fn new(service: Arc<Service>, index: usize, peer: Arc<Peer>) -> Self {
        Self {
            service,
            index,
            peer,
            session: None,
            request: None,
            last_token: 0,
        }
    }

    pub fn run(mut self) {
        let stops_daemon = self.serve();
        self.finish();
        if stops_daemon {
            // This connection is closed, so the rest may be interrupted.
            {
                let mut state = lock(&self.service.state);
                state.slots[self.index].final_response_inflight = false;
                state.activation_response_inflight = false;
            }
            self.service.interrupt_connections(None);
        }
    }

    /// Handles the first frame, and the session after a HELLO. Returns whether
    /// this connection's own request is stopping the daemon.
    fn serve(&mut self) -> bool {
        let connection = self.peer.connection;
        let first = connection.receive_bounded(
            seams::first_frame_timeout_ms(self.service.request_timeout_ms),
            wire::ACTIVATION_REQUEST_SIZE,
        );
        if first.status != 1 || first.kind != wire::REQUEST {
            return false;
        }
        match first.operation {
            op::ACTIVATION_SHUTDOWN => {
                return self.activation(first.payload());
            }
            op::STOP => return self.stop(first.payload()),
            op::STATUS => self.status(first.payload()),
            op::HELLO => {
                if let Some((version, build)) =
                    wire::decode_hello_request(first.payload())
                    && self.hello(&version, &build)
                {
                    self.serve_session();
                }
            }
            _ => {}
        }
        false
    }

    /// Admits the client and reports whether its session may start.
    fn hello(&mut self, version: &[u8; VERSION_CAP], build: &Build) -> bool {
        let service = self.service.clone();
        let connection = self.peer.connection;
        // SAFETY: Every string is terminated.
        let conflict = unsafe {
            native::compare(
                service.version.as_ptr(),
                service.build.as_ptr(),
                version.as_ptr().cast(),
                build.as_ptr().cast(),
            )
        };
        if conflict.status == HELLO_INVALID {
            return false;
        }
        if conflict.status != HELLO_COMPATIBLE {
            // SAFETY: The path and record are live for the call.
            if !unsafe {
                native::cbm_daemon_conflict_log_append(
                    service.conflict_log_path.as_ptr(),
                    &conflict,
                    service.conflict_log_cap,
                )
            } {
                log(
                    LOG_ERROR,
                    c"daemon.conflict_log_append_failed",
                    &[(c"path", &service.conflict_log_path)],
                );
            }
            let message = conflict.message().unwrap_or([0; MESSAGE_CAP]);
            let mut answer = HelloResponse::new(CONNECT_CONFLICT, conflict);
            answer.message = message;
            answer.send(connection);
            return false;
        }

        // SAFETY: The images live as long as the service and lock themselves.
        if !unsafe {
            native::mori_daemon_peer_image_admit(
                service.images,
                self.peer.process_id,
                build.as_ptr().cast(),
            )
        } {
            // Without an answer the client would take this for a slow start.
            rejection(IMAGE_REJECTED).send(connection);
            return false;
        }

        let Some(client_id) = service.admit(self.index) else {
            rejection(STOPPING).send(connection);
            return false;
        };
        if let Some(callbacks) = service.application {
            // SAFETY: C keeps the callbacks and their context valid until the
            // service is freed.
            let session = unsafe {
                (callbacks.session_open)(
                    callbacks.context,
                    client_id,
                    self.peer.process_id,
                )
            };
            if session.is_null() {
                self.reject_admitted(
                    c"CBM daemon session initialization failed",
                );
                return false;
            }
            self.session = Some(AppSession {
                callbacks,
                session,
                cancelled: false,
            });
        }
        if !service.commit(self.index) {
            // The daemon began stopping while the session opened.
            self.reject_admitted(STOPPING);
            return false;
        }
        let mut answer = HelloResponse::new(CONNECT_ACCEPTED, conflict);
        answer.client_id = client_id;
        answer.process_id = self.peer.process_id;
        answer.send(connection)
    }

    /// Releases a client that was admitted but never committed, then tells it.
    fn reject_admitted(&mut self, reason: &CStr) {
        self.service.set_final_response(self.index, true);
        self.disconnect();
        rejection(reason).send(self.peer.connection);
        self.service.set_final_response(self.index, false);
    }

    fn serve_session(&mut self) {
        while self.service.is_running() {
            let frame = self.peer.connection.receive(WAIT_FOREVER);
            if frame.status != 1 || frame.kind != wire::REQUEST {
                // The last client's exit stops the daemon, so record why this
                // one ended.
                let kind = if frame.status == 1 {
                    c"non_request"
                } else {
                    c"none"
                };
                log(
                    LOG_INFO,
                    c"daemon.connection_end",
                    &[
                        (c"received", &decimal(frame.status)),
                        (c"frame_type", kind),
                    ],
                );
                return;
            }
            let payload = frame.payload();
            let keep = match frame.operation {
                op::APPLICATION_REQUEST => self.application(payload),
                op::APPLICATION_CANCEL => self.cancel(payload),
                op::CLOSE_INTENT if payload.is_empty() => {
                    // Keep reading: the request that is still running has an
                    // answer to unwind, and EOF follows.
                    self.disconnect();
                    true
                }
                op::DISCONNECT if payload.is_empty() => {
                    self.service.set_final_response(self.index, true);
                    self.disconnect();
                    self.peer.send_frame(op::DISCONNECT, &1_u32.to_be_bytes());
                    self.service.set_final_response(self.index, false);
                    false
                }
                _ => false,
            };
            if !keep {
                return;
            }
        }
    }

    /// Starts a request thread. Returns false to drop the connection.
    fn application(&mut self, payload: &[u8]) -> bool {
        let Some((token, body)) = wire::decode_application_request(payload)
        else {
            return false;
        };
        if token <= self.last_token {
            return false;
        }
        // Every answer consumes the token, BUSY included. A reused token would
        // make a late cancel ambiguous.
        self.last_token = token;
        let refuse = |status| self.peer.respond(token, status, &[], false);
        let Some(session) = &self.session else {
            return refuse(application::UNAVAILABLE);
        };
        if let Some(request) = &mut self.request {
            if !request.done.load(Ordering::Acquire) || !request.thread.join() {
                return refuse(application::BUSY);
            }
            self.request = None;
        }
        let mut copy = Vec::new();
        if copy.try_reserve_exact(body.len()).is_err() {
            return refuse(application::HANDLER_ERROR);
        }
        copy.extend_from_slice(body);
        let done = Arc::new(AtomicBool::new(false));
        let job = RequestJob {
            callbacks: session.callbacks,
            session: session.session,
            token,
            body: copy,
            peer: self.peer.clone(),
            done: done.clone(),
        };
        let Some(thread) = Thread::spawn(move || job.run()) else {
            return refuse(application::HANDLER_ERROR);
        };
        self.request = Some(Request {
            token,
            done,
            thread,
        });
        true
    }

    /// Forwards a cancel for the running request. Any other token is stale and
    /// ignored, and a cancel never has an answer.
    fn cancel(&self, payload: &[u8]) -> bool {
        let token = match payload.try_into().map(u64::from_be_bytes) {
            Ok(token) if token != 0 => token,
            _ => return false,
        };
        if let (Some(session), Some(request)) = (&self.session, &self.request)
            && request.token == token
            && !request.done.load(Ordering::Acquire)
        {
            // SAFETY: The session is open until finish().
            unsafe {
                (session.callbacks.request_cancel)(
                    session.callbacks.context,
                    session.session,
                    token,
                );
            }
        }
        true
    }

    fn disconnect(&mut self) {
        let session = &mut self.session;
        self.service.release_client(self.index, &self.peer, || {
            if let Some(session) =
                session.as_mut().filter(|session| !session.cancelled)
            {
                session.cancelled = true;
                // SAFETY: The session is open until finish().
                unsafe {
                    (session.callbacks.session_cancel)(
                        session.callbacks.context,
                        session.session,
                    );
                }
            }
        });
    }

    /// Waits for the request thread after its session was cancelled.
    fn join_request(&mut self) -> bool {
        const COMPONENT: &CStr = c"application_request_join";
        let Some(request) = &mut self.request else {
            return true;
        };
        let mut deadline =
            deadline_after(seams::abandoned_request_join_timeout_ms());
        while !request.done.load(Ordering::Acquire) {
            if now_ms() >= deadline {
                // The handler ignores cancellation. Waiting on would leave a
                // dead daemon that holds its socket, so end the process and
                // let the next client start a fresh one.
                log(
                    LOG_ERROR,
                    c"daemon.application_request_unresponsive",
                    &[
                        (c"peer_pid", &decimal(self.peer.process_id)),
                        (c"request_token", &decimal(request.token)),
                    ],
                );
                if !seams::containment_hook(COMPONENT) {
                    fail_stop(COMPONENT);
                }
                deadline = u64::MAX;
            }
            wait_tick(deadline);
        }
        if !request.thread.join() {
            return false;
        }
        self.request = None;
        true
    }

    /// Releases everything the connection holds.
    fn finish(&mut self) {
        self.disconnect();
        if !self.join_request() {
            // The request thread may still use the session and connection.
            // Leave both, which also keeps the service from exiting.
            return;
        }
        if let Some(session) = self.session.take() {
            // SAFETY: No request thread is left, and take() makes this the
            // only close.
            unsafe {
                (session.callbacks.session_close)(
                    session.callbacks.context,
                    session.session,
                );
            }
        }
        // Outside the service lock, so a slow peer delays nobody else.
        self.peer.connection.drain(DRAIN_TIMEOUT_MS);
        self.service.finish_connection(self.index);
    }

    /// Whether the peer process runs the build that its request names. That
    /// build may differ from this daemon's.
    fn matches_claim(&self, build: &Build) -> bool {
        // SAFETY: The images live as long as the service, and the build is
        // terminated.
        unsafe {
            native::mori_daemon_peer_image_matches_claim(
                self.service.images,
                self.peer.process_id,
                build.as_ptr().cast(),
            )
        }
    }

    fn control_build(&self, payload: &[u8]) -> Option<Build> {
        wire::decode_control_request(payload)
            .filter(|build| self.matches_claim(build))
    }

    fn clients(&self, state: &State) -> Clients {
        Clients::collect(state.committed_clients, state.client_pids(self.index))
    }

    fn status(&self, payload: &[u8]) {
        let service = &self.service;
        let mut answer = [0; wire::STATUS_RESPONSE_SIZE];
        if self.control_build(payload).is_some() {
            let state = lock(&service.state);
            let version = service.version.as_bytes();
            let shown = version.len().min(wire::STATUS_VERSION_CAP - 1);
            answer = StatusResponse {
                permanent: service.permanent,
                stopping: state.phase != Phase::Running,
                daemon_pid: std::process::id(),
                clients: self.clients(&state),
                build: wire::text_field(service.build.as_bytes())
                    .unwrap_or([0; BUILD_CAP]),
                version: wire::text_field(&version[..shown]).unwrap_or_default(),
            }
            .encode();
        }
        self.peer.send_frame(op::STATUS, &answer);
    }

    /// Begins the shutdown that this connection asked for. The answer goes out
    /// before anyone may interrupt this connection.
    fn begin_requested_stop(&self, state: &mut State, reason: &CStr) -> bool {
        if state.phase != Phase::Running {
            return false;
        }
        let deadline = deadline_after(self.service.shutdown_timeout_ms);
        state.begin_stopping(deadline, false, reason);
        state.activation_shutdown_requested = true;
        state.activation_response_inflight = true;
        state.slots[self.index].final_response_inflight = true;
        true
    }

    fn stop(&self, payload: &[u8]) -> bool {
        let mut answer = [0; wire::STOP_RESPONSE_SIZE];
        let mut accepted = false;
        if let Some(build) = self.control_build(payload) {
            {
                let mut state = lock(&self.service.state);
                let clients = self.clients(&state);
                let busy = state.committed_clients > 0;
                accepted = !busy
                    && self.begin_requested_stop(
                        &mut state,
                        c"daemon_stop_requested",
                    );
                answer = StopResponse {
                    accepted,
                    busy,
                    clients,
                }
                .encode();
            }
            if accepted {
                log(
                    LOG_INFO,
                    c"daemon.stop_requested",
                    &[
                        (c"requester_pid", &decimal(self.peer.process_id)),
                        (c"requester_build", c_text(&build)),
                    ],
                );
                self.service.interrupt_connections(Some(self.index));
            }
        }
        self.peer.send_frame(op::STOP, &answer);
        accepted
    }

    fn activation(&self, payload: &[u8]) -> bool {
        let request = wire::decode_activation_request(payload)
            .filter(|(_, version, build)| valid_identity(version, build))
            .filter(|(_, _, build)| self.matches_claim(build));
        let mut answer = ActivationResponse::default();
        if request.is_some() {
            let mut state = lock(&self.service.state);
            answer.clients = state.committed_clients as u64;
            // This connection is not one that the shutdown drains.
            answer.connections =
                state.active_connections.saturating_sub(1) as u64;
            answer.accepted =
                self.begin_requested_stop(&mut state, c"activation_shutdown");
        }
        let Some((action, _, build)) =
            request.as_ref().filter(|_| answer.accepted)
        else {
            self.peer
                .send_frame(op::ACTIVATION_SHUTDOWN, &answer.encode());
            return false;
        };
        log(
            LOG_INFO,
            c"daemon.activation_shutdown",
            &[
                (c"requester_pid", &decimal(self.peer.process_id)),
                (c"requester_build", c_text(build)),
                (c"action", action.name()),
                (c"active_clients", &decimal(answer.clients)),
                (c"active_connections", &decimal(answer.connections)),
            ],
        );
        // The requester may replace the binary once it reads the answer, so
        // stop every other session first.
        self.service.interrupt_connections(Some(self.index));
        if !self
            .peer
            .send_frame(op::ACTIVATION_SHUTDOWN, &answer.encode())
        {
            log(
                LOG_ERROR,
                c"daemon.activation_shutdown_ack_failed",
                &[
                    (c"shutdown", c"accepted"),
                    (c"requester_build", c_text(build)),
                    (c"action", action.name()),
                ],
            );
        }
        true
    }
}

fn c_text(field: &[u8]) -> &CStr {
    CStr::from_bytes_until_nul(field).unwrap_or_default()
}

/// Applies the service's text rules to a decoded identity.
fn valid_identity(version: &[u8; VERSION_CAP], build: &Build) -> bool {
    let (version, build) = (version.as_ptr().cast(), build.as_ptr().cast());
    // SAFETY: Both fields are terminated.
    unsafe { native::compare(version, build, version, build) }.status
        == HELLO_COMPATIBLE
}
