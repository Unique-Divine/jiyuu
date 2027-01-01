//! The client half of the daemon protocol.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::{null_mut, write_bytes};
use std::slice;
use std::sync::Mutex;

use super::native::{
    Conflict, Connection, Endpoint, HELLO_COMPATIBLE, HELLO_INVALID, Identity,
    Received, WAIT_FOREVER, compare, lock, native_copy,
};
use super::seams::{HelloPoint, hello_point};
use super::wire::{self, Activation, MESSAGE_CAP, application, op};

const CONNECT_ACCEPTED: u32 = 1;
const CONNECT_CONFLICT: u32 = 2;
const CONNECT_REJECTED: u32 = 3;
const HELLO_VERSION_CONFLICT: u32 = 2;
const HELLO_PROTOCOL_CONFLICT: u32 = 4;
const HELLO_CACHE_CONFLICT: u32 = 7;

const CANCEL_ERROR: c_int = -1;
const CANCEL_STALE: c_int = 0;
const CANCEL_ACCEPTED: c_int = 1;

const INVALID_TOKEN: u64 = 0;

/// Matches cbm_daemon_runtime_connect_result_t.
#[repr(C)]
pub struct ConnectResult {
    status: u32,
    hello_status: u32,
    client_id: u64,
    authenticated_process_id: u64,
    muted_endpoint_holder_pid: u64,
    conflict: Conflict,
    message: [u8; MESSAGE_CAP],
}

/// Matches cbm_daemon_runtime_status_t.
#[repr(C)]
pub struct Status {
    permanent: bool,
    stopping: bool,
    committed_clients: u16,
    daemon_pid: u32,
    client_count: u8,
    client_pids: [u32; wire::CONTROL_CLIENT_CAP],
    build_fingerprint: wire::Build,
    semantic_version: [u8; wire::STATUS_VERSION_CAP],
    muted_endpoint_holder_pid: u64,
}

/// Matches cbm_daemon_runtime_stop_result_t.
#[repr(C)]
pub struct StopResult {
    accepted: bool,
    busy: bool,
    committed_clients: u16,
    client_count: u8,
    client_pids: [u32; wire::CONTROL_CLIENT_CAP],
}

/// Matches cbm_daemon_runtime_activation_result_t.
#[repr(C)]
pub struct ActivationResult {
    accepted: bool,
    active_clients: u64,
    active_connections: u64,
}

const _: () = {
    assert!(size_of::<ConnectResult>() == 944);
    assert!(size_of::<Status>() == 136);
    assert!(size_of::<StopResult>() == 40);
    assert!(size_of::<ActivationResult>() == 24);
};

/// Zeroes a C output record and lends it back.
///
/// # Safety
///
/// `out` is null or points to a writable record for which zero is valid.
unsafe fn cleared<'a, T>(out: *mut T) -> Option<&'a mut T> {
    if out.is_null() {
        return None;
    }
    unsafe {
        write_bytes(out, 0, 1);
        out.as_mut()
    }
}

/// Encodes the identity once the service policy accepts its text.
///
/// # Safety
///
/// The identity's strings are null or readable up to their terminator or
/// their field capacity.
pub unsafe fn hello_request(
    identity: Option<&Identity>,
) -> Option<[u8; wire::HELLO_REQUEST_SIZE]> {
    let identity = identity?;
    let (version, build) =
        (identity.semantic_version, identity.build_fingerprint);
    // SAFETY: The comparison checks both strings within their capacities. Only
    // a compatible result proves that they are terminated.
    unsafe {
        if compare(identity, identity).status != HELLO_COMPATIBLE {
            return None;
        }
        wire::encode_hello_request(
            identity.protocol_abi,
            CStr::from_ptr(version).to_bytes(),
            CStr::from_ptr(build).to_bytes(),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_hello_request_encode(
    out: *mut [u8; wire::HELLO_REQUEST_SIZE],
    identity: *const Identity,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: C lends the identity and a full request buffer.
    unsafe {
        let Some(request) = hello_request(identity.as_ref()) else {
            return false;
        };
        out.write(request);
    }
    true
}

impl ConnectResult {
    /// Loads an answer and reports whether it is a consistent one.
    fn load(&mut self, payload: &[u8]) -> bool {
        let Some(answer) = wire::HelloResponse::decode(payload) else {
            return false;
        };
        self.status = answer.connect_status;
        self.hello_status = answer.hello_status;
        self.client_id = answer.client_id;
        self.authenticated_process_id = answer.process_id;
        self.conflict = Conflict {
            status: answer.conflict_status,
            active_version: answer.active_version,
            active_build: answer.active_build,
            requested_version: answer.requested_version,
            requested_build: answer.requested_build,
            ..Conflict::EMPTY
        };
        self.message = answer.message;
        let anonymous =
            self.client_id == 0 && self.authenticated_process_id == 0;
        match self.status {
            CONNECT_ACCEPTED => {
                self.hello_status == HELLO_COMPATIBLE
                    && answer.conflict_status == HELLO_COMPATIBLE
                    && self.client_id != 0
                    && self.authenticated_process_id != 0
            }
            CONNECT_CONFLICT => {
                (HELLO_VERSION_CONFLICT..=HELLO_PROTOCOL_CONFLICT)
                    .contains(&self.hello_status)
                    && answer.conflict_status == self.hello_status
                    && anonymous
                    && self.word_conflict()
            }
            CONNECT_REJECTED => {
                self.hello_status == HELLO_INVALID
                    && answer.conflict_status == HELLO_INVALID
                    && anonymous
            }
            _ => false,
        }
    }

    /// Only the daemon knows its protocol number, so its own sentence stands.
    /// A daemon older than the protocol version refuses every other build and
    /// does not name the command that fixes it, so the client words that
    /// refusal.
    fn word_conflict(&mut self) -> bool {
        let Some(message) = self.conflict.message() else {
            return false;
        };
        if self.hello_status != HELLO_PROTOCOL_CONFLICT {
            self.message = message;
            return true;
        }
        // It reaches a terminal.
        let sentence = wire::text(&self.message);
        !sentence.is_empty()
            && sentence.iter().all(|byte| (0x20..=0x7e).contains(byte))
    }

    /// An accepting daemon returns its cache fingerprint as the message, and
    /// one older than the protocol version returns nothing. Turns the result
    /// into a conflict when the daemon serves another cache.
    ///
    /// # Safety
    ///
    /// As in [`compare`], for `identity`.
    unsafe fn cache_matches(&mut self, identity: &Identity) -> bool {
        let active = Identity {
            semantic_version: self.conflict.active_version.as_ptr().cast(),
            build_fingerprint: self.conflict.active_build.as_ptr().cast(),
            cache_fingerprint: self.message.as_ptr().cast(),
            protocol_abi: identity.protocol_abi,
        };
        // SAFETY: The decoded fields are terminated and outlive the call.
        let conflict = unsafe { compare(&active, identity) };
        self.message = [0; MESSAGE_CAP];
        if conflict.status != HELLO_CACHE_CONFLICT {
            return true;
        }
        self.status = CONNECT_CONFLICT;
        self.hello_status = conflict.status;
        self.client_id = 0;
        self.authenticated_process_id = 0;
        self.message = conflict.message().unwrap_or([0; MESSAGE_CAP]);
        self.conflict = conflict;
        false
    }
}

/// Exchanges one request on its own connection. `held_by` receives the process
/// that accepted the connection but did not serve the operation.
unsafe fn one_shot(
    endpoint: *const Endpoint,
    timeout_ms: u32,
    operation: u16,
    request: &[u8],
    response_size: usize,
    held_by: Option<&mut u64>,
) -> Received {
    // SAFETY: The caller lends a live endpoint.
    let Some(connection) =
        (unsafe { Connection::connect(endpoint, timeout_ms) })
    else {
        return Received::none();
    };
    let sent = connection.send(wire::REQUEST, operation, request);
    let received = if sent {
        connection.receive_bounded(timeout_ms, response_size)
    } else {
        Received::none()
    };
    // Silence means a dead runtime behind a live socket. A response to another
    // operation is the accept loop's rejection when no worker is free.
    let unserved = received.status != 1
        || (received.kind == wire::RESPONSE && received.operation != operation);
    if let Some(held_by) = held_by
        && sent
        && unserved
    {
        *held_by = connection.peer_pid();
    }
    connection.close();
    received
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_request_activation_shutdown(
    endpoint: *const Endpoint,
    identity: *const Identity,
    action: u32,
    timeout_ms: u32,
    result_out: *mut ActivationResult,
) -> bool {
    // SAFETY: C lends the endpoint, identity and output for the call.
    let (result, request) = unsafe {
        let Some(result) = cleared(result_out) else {
            return false;
        };
        if endpoint.is_null() || timeout_ms == WAIT_FOREVER {
            return false;
        }
        // Install must be able to stop a daemon of any protocol.
        let identity = identity.as_ref().map(|identity| Identity {
            protocol_abi: wire::RENDEZVOUS_ABI,
            ..*identity
        });
        let (Some(action), Some(hello)) = (
            Activation::from_wire(action),
            hello_request(identity.as_ref()),
        ) else {
            return false;
        };
        (result, wire::encode_activation_request(action, &hello))
    };
    let received = unsafe {
        one_shot(
            endpoint,
            timeout_ms,
            op::ACTIVATION_SHUTDOWN,
            &request,
            wire::ACTIVATION_RESPONSE_SIZE,
            None,
        )
    };
    let Some(answer) = received
        .response(op::ACTIVATION_SHUTDOWN)
        .and_then(wire::ActivationResponse::decode)
    else {
        return false;
    };
    result.accepted = answer.accepted;
    result.active_clients = answer.clients;
    result.active_connections = answer.connections;
    true
}

/// Sends a STATUS or STOP request. `None` means it was not sent.
unsafe fn control(
    endpoint: *const Endpoint,
    identity: *const Identity,
    timeout_ms: u32,
    operation: u16,
    response_size: usize,
    held_by: Option<&mut u64>,
) -> Option<Received> {
    // SAFETY: C lends the endpoint and a terminated fingerprint.
    unsafe {
        let build = identity.as_ref()?.build_fingerprint;
        if endpoint.is_null() || build.is_null() || timeout_ms == WAIT_FOREVER {
            return None;
        }
        let request =
            wire::encode_control_request(CStr::from_ptr(build).to_bytes())?;
        Some(one_shot(
            endpoint,
            timeout_ms,
            operation,
            &request,
            response_size,
            held_by,
        ))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_request_status(
    endpoint: *const Endpoint,
    identity: *const Identity,
    timeout_ms: u32,
    status_out: *mut Status,
) -> bool {
    // SAFETY: C lends every argument for the call.
    let Some(status) = (unsafe { cleared(status_out) }) else {
        return false;
    };
    let received = unsafe {
        control(
            endpoint,
            identity,
            timeout_ms,
            op::STATUS,
            wire::STATUS_RESPONSE_SIZE,
            Some(&mut status.muted_endpoint_holder_pid),
        )
    };
    let Some(answer) = received
        .as_ref()
        .and_then(|received| received.response(op::STATUS))
        .and_then(wire::StatusResponse::decode)
    else {
        return false;
    };
    status.permanent = answer.permanent;
    status.stopping = answer.stopping;
    status.committed_clients = answer.clients.committed;
    status.daemon_pid = answer.daemon_pid;
    status.client_count = answer.clients.listed;
    status.client_pids = answer.clients.pids;
    status.build_fingerprint = answer.build;
    status.semantic_version = answer.version;
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_request_stop(
    endpoint: *const Endpoint,
    identity: *const Identity,
    timeout_ms: u32,
    result_out: *mut StopResult,
) -> bool {
    // SAFETY: C lends every argument for the call.
    let Some(result) = (unsafe { cleared(result_out) }) else {
        return false;
    };
    let received = unsafe {
        control(
            endpoint,
            identity,
            timeout_ms,
            op::STOP,
            wire::STOP_RESPONSE_SIZE,
            None,
        )
    };
    let Some(answer) = received
        .as_ref()
        .and_then(|received| received.response(op::STOP))
        .and_then(wire::StopResponse::decode)
    else {
        return false;
    };
    result.accepted = answer.accepted;
    result.busy = answer.busy;
    result.committed_clients = answer.clients.committed;
    result.client_count = answer.clients.listed;
    result.client_pids = answer.clients.pids;
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_conflict_remedy_format(
    active: *const Status,
    out: *mut c_char,
    out_size: usize,
) -> bool {
    if out.is_null() || out_size == 0 {
        return false;
    }
    // SAFETY: C lends an optional status and `out_size` writable bytes.
    unsafe {
        out.write(0);
        let active = active.as_ref().map(|status| wire::StatusResponse {
            permanent: status.permanent,
            stopping: status.stopping,
            daemon_pid: status.daemon_pid,
            clients: wire::Clients {
                committed: status.committed_clients,
                listed: status.client_count,
                pids: status.client_pids,
            },
            build: status.build_fingerprint,
            version: status.semantic_version,
        });
        let text = wire::conflict_remedy(active.as_ref());
        if text.len() >= out_size {
            return false;
        }
        out.cast::<u8>()
            .copy_from_nonoverlapping(text.as_ptr(), text.len());
        out.add(text.len()).write(0);
    }
    true
}

struct State {
    /// None once close_finish has taken it.
    connection: Option<Connection>,
    usable: bool,
    exchange_active: bool,
    closing: bool,
    close_interrupted_exchange: bool,
    next_token: u64,
    last_started_token: u64,
    active_token: u64,
    pending_cancel_token: u64,
    request_sent: bool,
    cancel_sent: bool,
}

impl State {
    /// The connection, while new exchanges are still allowed on it.
    fn open(&self) -> Option<Connection> {
        self.connection.filter(|_| self.usable && !self.closing)
    }
}

/// Lock order is exchange, send, state. `exchange` allows one request at a
/// time, and `send` keeps frames whole and a cancel behind its request.
pub struct Client {
    exchange: Mutex<()>,
    send: Mutex<()>,
    state: Mutex<State>,
    client_id: u64,
    authenticated_process_id: u64,
}

impl Client {
    fn mark_unusable(&self) {
        lock(&self.state).usable = false;
    }

    fn reserve(&self) -> Option<u64> {
        let mut state = lock(&self.state);
        state.open()?;
        if state.active_token != INVALID_TOKEN
            || state.next_token != state.last_started_token
        {
            return None;
        }
        state.next_token = state.next_token.checked_add(1)?;
        Some(state.next_token)
    }

    fn cancel(&self, token: u64) -> c_int {
        {
            let mut state = lock(&self.state);
            if state.open().is_none() {
                return CANCEL_ERROR;
            }
            if state.active_token == token {
                state.pending_cancel_token = token;
                if !state.request_sent || state.cancel_sent {
                    return CANCEL_ACCEPTED;
                }
            } else if state.active_token == INVALID_TOKEN
                && token == state.next_token
                && token > state.last_started_token
            {
                // The token is reserved but its request was not sent yet. The
                // request sends this cancel right after itself.
                state.pending_cancel_token = token;
                return CANCEL_ACCEPTED;
            } else {
                return CANCEL_STALE;
            }
        }

        let _send = lock(&self.send);
        let connection = {
            let mut state = lock(&self.state);
            let Some(connection) = state.open() else {
                return CANCEL_ERROR;
            };
            if state.active_token != token {
                return CANCEL_STALE;
            }
            if state.cancel_sent {
                // The request or another caller sent it while this one waited.
                return CANCEL_ACCEPTED;
            }
            if !state.request_sent {
                return CANCEL_STALE;
            }
            state.cancel_sent = true;
            connection
        };
        if connection.send(
            wire::REQUEST,
            op::APPLICATION_CANCEL,
            &token.to_be_bytes(),
        ) {
            return CANCEL_ACCEPTED;
        }
        self.mark_unusable();
        connection.interrupt();
        CANCEL_ERROR
    }

    /// Sends the request, then a cancel that arrived before it. Returns
    /// whether both reached the transport.
    fn send_request(
        &self,
        connection: Connection,
        token: u64,
        frame: &[u8],
        request_sent: &mut bool,
    ) -> bool {
        let _send = lock(&self.send);
        let can_send = lock(&self.state).open().is_some();
        let sent = can_send
            && connection.send(wire::REQUEST, op::APPLICATION_REQUEST, frame);
        *request_sent = sent;
        let send_cancel = {
            let mut state = lock(&self.state);
            state.request_sent = sent;
            let send_cancel = sent
                && !state.closing
                && state.pending_cancel_token == token
                && !state.cancel_sent;
            state.cancel_sent |= send_cancel;
            send_cancel
        };
        if send_cancel
            && !connection.send(
                wire::REQUEST,
                op::APPLICATION_CANCEL,
                &token.to_be_bytes(),
            )
        {
            self.mark_unusable();
            return false;
        }
        sent
    }

    /// Runs one exchange. The response is a malloc allocation, or null when it
    /// is empty.
    fn request(
        &self,
        token: u64,
        body: &[u8],
        request_sent: &mut bool,
        timeout_ms: u32,
    ) -> Option<(u32, *mut u8, u32)> {
        let frame = wire::encode_application_request(token, body)?;
        let _exchange = lock(&self.exchange);
        let connection = {
            let mut state = lock(&self.state);
            let connection = state.open()?;
            if token != state.next_token
                || token <= state.last_started_token
                || state.active_token != INVALID_TOKEN
            {
                return None;
            }
            state.exchange_active = true;
            state.last_started_token = token;
            state.active_token = token;
            state.request_sent = false;
            state.cancel_sent = false;
            if state.pending_cancel_token != token {
                state.pending_cancel_token = INVALID_TOKEN;
            }
            connection
        };
        let sent = self.send_request(connection, token, &frame, request_sent);
        drop(frame);
        let received = if sent {
            connection.receive(timeout_ms)
        } else {
            Received::none()
        };
        let answer =
            received
                .response(op::APPLICATION_REQUEST)
                .and_then(|payload| {
                    wire::decode_application_response(payload, token)
                });
        {
            let mut state = lock(&self.state);
            state.exchange_active = false;
            if state.active_token == token {
                state.active_token = INVALID_TOKEN;
                state.request_sent = false;
                state.cancel_sent = false;
            }
            if state.pending_cancel_token == token {
                state.pending_cancel_token = INVALID_TOKEN;
            }
            if answer.is_none() {
                state.usable = false;
            }
        }
        let (status, response) = answer?;
        if response.is_empty() {
            return Some((status, null_mut(), 0));
        }
        let copy = native_copy(response);
        (!copy.is_null()).then_some((status, copy, response.len() as u32))
    }

    fn close_begin(&self) -> bool {
        // Holding `send` orders this cancel after a request that is on its
        // way out. A request that comes later sees `closing` and is not sent.
        let _send = lock(&self.send);
        let (connection, cancel) = {
            let mut state = lock(&self.state);
            if state.closing {
                return false;
            }
            state.closing = true;
            state.close_interrupted_exchange = state.exchange_active;
            let Some(connection) =
                state.connection.filter(|_| state.exchange_active)
            else {
                return true;
            };
            let token = state.active_token;
            let cancel = (state.request_sent
                && !state.cancel_sent
                && token != INVALID_TOKEN)
                .then_some(token);
            state.cancel_sent |= cancel.is_some();
            (connection, cancel)
        };
        if let Some(token) = cancel {
            connection.send(
                wire::REQUEST,
                op::APPLICATION_CANCEL,
                &token.to_be_bytes(),
            );
        }
        // An interrupted exchange cannot run the DISCONNECT handshake. This
        // lets the daemon release the client before the socket closes.
        connection.send(wire::REQUEST, op::CLOSE_INTENT, &[]);
        connection.interrupt();
        true
    }

    fn close_finish(&self, timeout_ms: u32) -> bool {
        let _exchange = lock(&self.exchange);
        let connection = {
            let state = lock(&self.state);
            state.connection.filter(|_| {
                timeout_ms != WAIT_FOREVER
                    && !state.close_interrupted_exchange
                    && state.usable
            })
        };
        let acknowledged = connection.is_some_and(|connection| {
            let sent = {
                let _send = lock(&self.send);
                connection.send(wire::REQUEST, op::DISCONNECT, &[])
            };
            sent && connection.receive(timeout_ms).response(op::DISCONNECT)
                == Some(&1_u32.to_be_bytes()[..])
        });
        let connection = {
            let mut state = lock(&self.state);
            state.usable = false;
            state.exchange_active = false;
            state.connection.take()
        };
        if let Some(connection) = connection {
            connection.close();
        }
        acknowledged
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_connect(
    endpoint: *const Endpoint,
    identity: *const Identity,
    timeout_ms: u32,
    result_out: *mut ConnectResult,
) -> *mut Client {
    // SAFETY: C lends every argument for the call.
    unsafe {
        cbm_daemon_runtime_client_connect_patient(
            endpoint, identity, timeout_ms, timeout_ms, result_out,
        )
    }
}

/// Like cbm_daemon_runtime_client_connect, with a separate limit for the
/// daemon's answer. The connect limit covers a socket that is missing or
/// refuses, and a daemon that dies closes the connection at once.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_connect_patient(
    endpoint: *const Endpoint,
    identity: *const Identity,
    connect_timeout_ms: u32,
    answer_timeout_ms: u32,
    result_out: *mut ConnectResult,
) -> *mut Client {
    // SAFETY: C lends the endpoint, identity and output for the call.
    let (result, connection, identity, request) = unsafe {
        let Some(result) = cleared(result_out) else {
            return null_mut();
        };
        if endpoint.is_null()
            || connect_timeout_ms == WAIT_FOREVER
            || answer_timeout_ms == WAIT_FOREVER
        {
            return null_mut();
        }
        let identity = identity.as_ref();
        let Some((identity, request)) = identity.zip(hello_request(identity))
        else {
            return null_mut();
        };
        let Some(connection) = Connection::connect(endpoint, connect_timeout_ms)
        else {
            return null_mut();
        };
        (result, connection, identity, request)
    };
    hello_point(HelloPoint::ClientConnected);
    let sent = connection.send(wire::REQUEST, op::HELLO, &request);
    hello_point(HelloPoint::ClientSent);
    // A daemon that is full or stopping answers from its accept loop and
    // closes without reading this HELLO. If the close comes first, the send
    // fails while the daemon's reason is still queued here.
    let received = if sent {
        connection.receive_bounded(answer_timeout_ms, wire::HELLO_RESPONSE_SIZE)
    } else {
        connection.receive_after_failed_send(
            answer_timeout_ms,
            wire::HELLO_RESPONSE_SIZE,
        )
    };
    let valid = received
        .response(op::HELLO)
        .is_some_and(|payload| result.load(payload));
    if !sent && !(valid && result.status == CONNECT_REJECTED) {
        // Only a rejection can answer a HELLO that never arrived.
        // SAFETY: Zero is a valid result.
        unsafe { write_bytes(result, 0, 1) };
        connection.close();
        return null_mut();
    }
    if received.status != 1 {
        // The socket connected but nothing answered. Name its owner, because
        // the caller would otherwise report that no daemon is running.
        result.muted_endpoint_holder_pid = connection.peer_pid();
    }
    // SAFETY: hello_request accepted the identity's texts.
    if !valid
        || result.status != CONNECT_ACCEPTED
        || !unsafe { result.cache_matches(identity) }
    {
        connection.close();
        return null_mut();
    }
    Box::into_raw(Box::new(Client {
        exchange: Mutex::new(()),
        send: Mutex::new(()),
        state: Mutex::new(State {
            connection: Some(connection),
            usable: true,
            exchange_active: false,
            closing: false,
            close_interrupted_exchange: false,
            next_token: INVALID_TOKEN,
            last_started_token: INVALID_TOKEN,
            active_token: INVALID_TOKEN,
            pending_cancel_token: INVALID_TOKEN,
            request_sent: false,
            cancel_sent: false,
        }),
        client_id: result.client_id,
        authenticated_process_id: result.authenticated_process_id,
    }))
}

// Every function below borrows a client from cbm_daemon_runtime_client_connect.
// It stays valid until close_finish, which C calls after joining every thread
// that could use it.

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_id(client: *const Client) -> u64 {
    // SAFETY: The client is null or live.
    unsafe { client.as_ref() }.map_or(0, |client| client.client_id)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_process_id(
    client: *const Client,
) -> u64 {
    // SAFETY: The client is null or live.
    unsafe { client.as_ref() }
        .map_or(0, |client| client.authenticated_process_id)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_application_token_reserve(
    client: *const Client,
    token_out: *mut u64,
) -> bool {
    // SAFETY: The client is null or live, and the output is null or writable.
    let (client, token_out) = unsafe { (client.as_ref(), cleared(token_out)) };
    let (Some(client), Some(token_out)) = (client, token_out) else {
        return false;
    };
    let Some(token) = client.reserve() else {
        return false;
    };
    *token_out = token;
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_application_cancel(
    client: *const Client,
    token: u64,
) -> c_int {
    // SAFETY: The client is null or live.
    match unsafe { client.as_ref() } {
        Some(client) if token != INVALID_TOKEN => client.cancel(token),
        _ => CANCEL_ERROR,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_application_request_tagged(
    client: *const Client,
    token: u64,
    request: *const u8,
    request_length: u32,
    response_out: *mut *mut u8,
    response_length_out: *mut u32,
    request_sent_out: *mut bool,
    timeout_ms: u32,
) -> u32 {
    // SAFETY: The client is null or live, each output is null or writable, and
    // C lends `request_length` bytes.
    unsafe {
        let response = cleared(response_out);
        let response_length = cleared(response_length_out);
        let mut unused = false;
        let sent = cleared(request_sent_out).unwrap_or(&mut unused);
        let (Some(client), Some(response), Some(response_length)) =
            (client.as_ref(), response, response_length)
        else {
            return application::TRANSPORT_ERROR;
        };
        if timeout_ms == WAIT_FOREVER
            || request_length as usize > wire::APPLICATION_PAYLOAD_MAX
            || (request_length > 0 && request.is_null())
        {
            return application::TRANSPORT_ERROR;
        }
        let body = if request_length == 0 {
            &[]
        } else {
            slice::from_raw_parts(request, request_length as usize)
        };
        let Some((status, bytes, length)) =
            client.request(token, body, sent, timeout_ms)
        else {
            return application::TRANSPORT_ERROR;
        };
        *response = bytes;
        *response_length = length;
        status
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_application_request(
    client: *const Client,
    request: *const u8,
    request_length: u32,
    response_out: *mut *mut u8,
    response_length_out: *mut u32,
    timeout_ms: u32,
) -> u32 {
    // Check the arguments before reserving. A reserved token that no request
    // consumes would block every later one.
    let valid = !response_out.is_null()
        && !response_length_out.is_null()
        && timeout_ms != WAIT_FOREVER
        && request_length as usize <= wire::APPLICATION_PAYLOAD_MAX
        && (request_length == 0 || !request.is_null());
    // SAFETY: The client is null or live, and C lends every other pointer.
    unsafe {
        // Zero is not a token, so request_tagged() refuses it after clearing
        // the outputs.
        let token = client
            .as_ref()
            .filter(|_| valid)
            .and_then(Client::reserve)
            .unwrap_or(INVALID_TOKEN);
        cbm_daemon_runtime_client_application_request_tagged(
            client,
            token,
            request,
            request_length,
            response_out,
            response_length_out,
            null_mut(),
            timeout_ms,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_close_begin(
    client: *const Client,
) -> bool {
    // SAFETY: The client is null or live.
    unsafe { client.as_ref() }.is_some_and(Client::close_begin)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_close_finish(
    client: *mut Client,
    timeout_ms: u32,
) -> bool {
    // SAFETY: C calls this once, after joining every other user of the client.
    unsafe {
        if !client
            .as_ref()
            .is_some_and(|client| lock(&client.state).closing)
        {
            return false;
        }
        Box::from_raw(client).close_finish(timeout_ms)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_runtime_client_close(
    client: *mut Client,
    timeout_ms: u32,
) -> bool {
    // SAFETY: As in the two steps.
    unsafe {
        cbm_daemon_runtime_client_close_begin(client)
            && cbm_daemon_runtime_client_close_finish(client, timeout_ms)
    }
}

#[cfg(all(test, feature = "c-backend"))]
mod tests {
    use super::*;

    fn refusal(hello_status: u32, message: &[u8]) -> wire::HelloResponse {
        wire::HelloResponse {
            connect_status: CONNECT_CONFLICT,
            hello_status,
            client_id: 0,
            process_id: 0,
            conflict_status: hello_status,
            active_version: wire::text_field(b"0.14.6").unwrap(),
            active_build: wire::text_field(&[b'a'; 64]).unwrap(),
            requested_version: wire::text_field(b"0.14.8").unwrap(),
            requested_build: wire::text_field(&[b'b'; 64]).unwrap(),
            message: wire::text_field(message).unwrap(),
        }
    }

    fn load(payload: &[u8]) -> (bool, u32, String) {
        // SAFETY: Zero is a valid result.
        let mut result: ConnectResult = unsafe { std::mem::zeroed() };
        let valid = result.load(payload);
        let message = wire::text(&result.message).to_vec();
        (valid, result.status, String::from_utf8(message).unwrap())
    }

    #[test]
    fn a_refusal_names_both_sides_and_the_fix() {
        let sentence = "this client (Mori 0.14.8, daemon protocol 2) cannot \
            use the running daemon (Mori 0.14.6, daemon protocol 1). Run \
            `mori daemon stop`, then retry.";
        let refused = refusal(HELLO_PROTOCOL_CONFLICT, sentence.as_bytes());
        assert_eq!(
            load(&refused.encode()),
            (true, CONNECT_CONFLICT, sentence.into())
        );

        // A daemon from before the protocol version does not name the command.
        for status in [HELLO_VERSION_CONFLICT, 3] {
            let (valid, connect, message) =
                load(&refusal(status, b"close all sessions").encode());
            assert!(valid && connect == CONNECT_CONFLICT);
            for part in ["0.14.8", "0.14.6", "`mori daemon stop`"] {
                assert!(message.contains(part), "{part} not in {message}");
            }
        }
    }

    #[test]
    fn a_malformed_refusal_is_not_shown() {
        for message in [b"".as_slice(), b"\x1b[2J"] {
            let refused = refusal(HELLO_PROTOCOL_CONFLICT, message);
            assert!(!load(&refused.encode()).0);
        }
        assert!(!load(&refusal(5, b"store").encode()).0);
        let mut unterminated = refusal(HELLO_PROTOCOL_CONFLICT, b"x").encode();
        unterminated[286..].fill(b'x');
        assert_eq!(load(&unterminated), (false, 0, String::new()));
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "remedy_test.rs"]
mod remedy_test;

#[cfg(all(test, feature = "c-backend"))]
#[path = "connection_test.rs"]
mod connection_test;
