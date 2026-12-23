//! Payload layouts of the daemon protocol. Integers are big-endian and text
//! fields are NUL-terminated and zero-padded.
//!
//! The rendezvous, activation, status and stop layouts are frozen: binaries of
//! different builds exchange them. A change to the others may need a higher
//! `daemon_service::PROTOCOL_VERSION`.

use std::fmt::Write as _;

pub const REQUEST: u32 = 1;
pub const RESPONSE: u32 = 2;

/// Frame flags carry the operation. Never reuse 2 to 4, which are retired.
pub mod op {
    pub const HELLO: u16 = 1;
    pub const DISCONNECT: u16 = 5;
    pub const APPLICATION_REQUEST: u16 = 6;
    pub const APPLICATION_CANCEL: u16 = 7;
    pub const ACTIVATION_SHUTDOWN: u16 = 8;
    pub const CLOSE_INTENT: u16 = 9;
    pub const STATUS: u16 = 10;
    pub const STOP: u16 = 11;
}

/// Application result codes, shared by the wire and the C callbacks.
pub mod application {
    pub const TRANSPORT_ERROR: u32 = 0;
    pub const OK: u32 = 1;
    pub const BUSY: u32 = 2;
    pub const UNAVAILABLE: u32 = 3;
    pub const REJECTED: u32 = 4;
    pub const HANDLER_ERROR: u32 = 5;
    pub const CANCELLED: u32 = 6;
}

/// The first field of an activation request and answer, which must reach a
/// daemon of any protocol version.
pub const RENDEZVOUS_ABI: u32 = 1;
pub const VERSION_CAP: usize = 64;
pub const BUILD_CAP: usize = 65;
pub const MESSAGE_CAP: usize = 512;
pub const HELLO_REQUEST_SIZE: usize = 133;
pub const HELLO_RESPONSE_SIZE: usize = 798;
pub const ACTIVATION_REQUEST_SIZE: usize = 137;
pub const ACTIVATION_RESPONSE_SIZE: usize = 24;
pub const CONTROL_REQUEST_SIZE: usize = 65;
pub const CONTROL_CLIENT_CAP: usize = 8;
pub const STATUS_RESPONSE_SIZE: usize = 121;
pub const STOP_RESPONSE_SIZE: usize = 40;
pub const STATUS_VERSION_CAP: usize = 12;

const MAX_FRAME_SIZE: usize = 10 * 1024 * 1024;
/// The largest application request or response body.
pub const APPLICATION_PAYLOAD_MAX: usize = MAX_FRAME_SIZE - 16;
const APPLICATION_REQUEST_PREFIX: usize = 12;
const APPLICATION_RESPONSE_PREFIX: usize = 16;

pub type Version = [u8; VERSION_CAP];
pub type Build = [u8; BUILD_CAP];

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

pub fn get_u32(bytes: &[u8], at: usize) -> Option<u32> {
    array(bytes, at).map(u32::from_be_bytes)
}

pub fn get_u64(bytes: &[u8], at: usize) -> Option<u64> {
    array(bytes, at).map(u64::from_be_bytes)
}

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    out[at..at + bytes.len()].copy_from_slice(bytes);
}

/// The bytes before the first NUL.
pub fn text(field: &[u8]) -> &[u8] {
    field.split(|byte| *byte == 0).next().unwrap_or_default()
}

/// Copies text into a zero-padded field, or fails when it has no room for the
/// terminator.
pub fn text_field<const N: usize>(value: &[u8]) -> Option<[u8; N]> {
    let mut out = [0; N];
    if value.len() >= N {
        return None;
    }
    put(&mut out, 0, value);
    Some(out)
}

/// Accepts a field only when a NUL ends the text and every later byte is zero.
fn checked_field<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    let field = array::<N>(bytes, at)?;
    let length = text(&field).len();
    (length < N && field[length..].iter().all(|byte| *byte == 0))
        .then_some(field)
}

pub fn encode_hello_request(
    protocol: u32,
    version: &[u8],
    build: &[u8],
) -> Option<[u8; HELLO_REQUEST_SIZE]> {
    if version.is_empty() || build.is_empty() {
        return None;
    }
    let mut out = [0; HELLO_REQUEST_SIZE];
    put(&mut out, 0, &protocol.to_be_bytes());
    put(&mut out, 4, &text_field::<VERSION_CAP>(version)?);
    put(&mut out, 68, &text_field::<BUILD_CAP>(build)?);
    Some(out)
}

/// A well-formed request decodes whatever protocol it names, so the daemon can
/// answer a client that speaks another one.
pub fn decode_hello_request(payload: &[u8]) -> Option<(u32, Version, Build)> {
    if payload.len() != HELLO_REQUEST_SIZE {
        return None;
    }
    let protocol = get_u32(payload, 0)?;
    let version = checked_field::<VERSION_CAP>(payload, 4)?;
    let build = checked_field::<BUILD_CAP>(payload, 68)?;
    (version[0] != 0 && build[0] != 0).then_some((protocol, version, build))
}

/// The HELLO answer. Every text field may be empty.
pub struct HelloResponse {
    pub connect_status: u32,
    pub hello_status: u32,
    pub client_id: u64,
    pub process_id: u64,
    pub conflict_status: u32,
    pub active_version: Version,
    pub active_build: Build,
    pub requested_version: Version,
    pub requested_build: Build,
    pub message: [u8; MESSAGE_CAP],
}

impl HelloResponse {
    pub fn encode(&self) -> [u8; HELLO_RESPONSE_SIZE] {
        let mut out = [0; HELLO_RESPONSE_SIZE];
        put(&mut out, 0, &self.connect_status.to_be_bytes());
        put(&mut out, 4, &self.hello_status.to_be_bytes());
        put(&mut out, 8, &self.client_id.to_be_bytes());
        put(&mut out, 16, &self.process_id.to_be_bytes());
        put(&mut out, 24, &self.conflict_status.to_be_bytes());
        put(&mut out, 28, text(&self.active_version));
        put(&mut out, 92, text(&self.active_build));
        put(&mut out, 157, text(&self.requested_version));
        put(&mut out, 221, text(&self.requested_build));
        put(&mut out, 286, text(&self.message));
        out
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != HELLO_RESPONSE_SIZE {
            return None;
        }
        Some(Self {
            connect_status: get_u32(payload, 0)?,
            hello_status: get_u32(payload, 4)?,
            client_id: get_u64(payload, 8)?,
            process_id: get_u64(payload, 16)?,
            conflict_status: get_u32(payload, 24)?,
            active_version: checked_field(payload, 28)?,
            active_build: checked_field(payload, 92)?,
            requested_version: checked_field(payload, 157)?,
            requested_build: checked_field(payload, 221)?,
            message: checked_field(payload, 286)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activation {
    Install = 1,
    Update = 2,
    Uninstall = 3,
}

impl Activation {
    pub fn from_wire(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Install),
            2 => Some(Self::Update),
            3 => Some(Self::Uninstall),
            _ => None,
        }
    }

    pub fn name(self) -> &'static std::ffi::CStr {
        match self {
            Self::Install => c"install",
            Self::Update => c"update",
            Self::Uninstall => c"uninstall",
        }
    }
}

pub fn encode_activation_request(
    action: Activation,
    hello: &[u8; HELLO_REQUEST_SIZE],
) -> [u8; ACTIVATION_REQUEST_SIZE] {
    let mut out = [0; ACTIVATION_REQUEST_SIZE];
    put(&mut out, 0, &(action as u32).to_be_bytes());
    put(&mut out, 4, hello);
    out
}

pub fn decode_activation_request(
    payload: &[u8],
) -> Option<(Activation, Version, Build)> {
    let action = Activation::from_wire(get_u32(payload, 0)?)?;
    let (abi, version, build) = decode_hello_request(payload.get(4..)?)?;
    (abi == RENDEZVOUS_ABI).then_some((action, version, build))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActivationResponse {
    pub accepted: bool,
    pub clients: u64,
    pub connections: u64,
}

impl ActivationResponse {
    pub fn encode(&self) -> [u8; ACTIVATION_RESPONSE_SIZE] {
        let mut out = [0; ACTIVATION_RESPONSE_SIZE];
        put(&mut out, 0, &RENDEZVOUS_ABI.to_be_bytes());
        put(&mut out, 4, &u32::from(self.accepted).to_be_bytes());
        put(&mut out, 8, &self.clients.to_be_bytes());
        put(&mut out, 16, &self.connections.to_be_bytes());
        out
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != ACTIVATION_RESPONSE_SIZE
            || get_u32(payload, 0)? != RENDEZVOUS_ABI
        {
            return None;
        }
        Some(Self {
            accepted: match get_u32(payload, 4)? {
                0 => false,
                1 => true,
                _ => return None,
            },
            clients: get_u64(payload, 8)?,
            connections: get_u64(payload, 16)?,
        })
    }
}

/// STATUS and STOP carry only the sender's build fingerprint, which must fill
/// the field exactly.
pub fn encode_control_request(
    build: &[u8],
) -> Option<[u8; CONTROL_REQUEST_SIZE]> {
    if build.len() != BUILD_CAP - 1 {
        return None;
    }
    text_field(build)
}

pub fn decode_control_request(payload: &[u8]) -> Option<Build> {
    let build: Build = payload.try_into().ok()?;
    (text(&build).len() == BUILD_CAP - 1).then_some(build)
}

/// The committed clients listed in a STATUS or STOP answer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Clients {
    pub committed: u16,
    pub listed: u8,
    pub pids: [u32; CONTROL_CLIENT_CAP],
}

impl Clients {
    /// Lists the first eight process IDs. The committed count is separate
    /// because it also covers the clients past the cap.
    pub fn collect(committed: usize, pids: impl Iterator<Item = u64>) -> Self {
        let mut clients = Self {
            committed: committed.try_into().unwrap_or(u16::MAX),
            ..Self::default()
        };
        for (slot, pid) in clients.pids.iter_mut().zip(pids) {
            *slot = pid as u32;
            clients.listed += 1;
        }
        clients
    }

    fn put_pids(&self, out: &mut [u8], at: usize) {
        for (index, pid) in self.pids.iter().enumerate() {
            put(out, at + index * 4, &pid.to_be_bytes());
        }
    }

    fn get(
        payload: &[u8],
        committed_at: usize,
        listed_at: usize,
        pids_at: usize,
    ) -> Option<Self> {
        let mut pids = [0; CONTROL_CLIENT_CAP];
        for (index, pid) in pids.iter_mut().enumerate() {
            *pid = get_u32(payload, pids_at + index * 4)?;
        }
        Some(Self {
            committed: array(payload, committed_at).map(u16::from_be_bytes)?,
            listed: (*payload.get(listed_at)?).min(CONTROL_CLIENT_CAP as u8),
            pids,
        })
    }
}

#[derive(Debug, PartialEq)]
pub struct StatusResponse {
    pub permanent: bool,
    pub stopping: bool,
    pub daemon_pid: u32,
    pub clients: Clients,
    pub build: Build,
    pub version: [u8; STATUS_VERSION_CAP],
}

impl StatusResponse {
    pub fn encode(&self) -> [u8; STATUS_RESPONSE_SIZE] {
        let mut out = [0; STATUS_RESPONSE_SIZE];
        out[0] = 1;
        out[1] = u8::from(self.permanent) | u8::from(self.stopping) << 1;
        put(&mut out, 2, &self.clients.committed.to_be_bytes());
        put(&mut out, 4, &self.daemon_pid.to_be_bytes());
        out[8] = self.clients.listed;
        self.clients.put_pids(&mut out, 12);
        put(&mut out, 44, &self.build);
        put(&mut out, 109, &self.version);
        out
    }

    /// Reads an answered status. A refusal is all zero and decodes to `None`.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != STATUS_RESPONSE_SIZE || payload[0] != 1 {
            return None;
        }
        let mut build = array::<BUILD_CAP>(payload, 44)?;
        build[BUILD_CAP - 1] = 0;
        let mut version = array::<STATUS_VERSION_CAP>(payload, 109)?;
        version[STATUS_VERSION_CAP - 1] = 0;
        Some(Self {
            permanent: payload[1] & 1 != 0,
            stopping: payload[1] & 2 != 0,
            daemon_pid: get_u32(payload, 4)?,
            clients: Clients::get(payload, 2, 8, 12)?,
            build,
            version,
        })
    }
}

#[derive(Debug, PartialEq)]
pub struct StopResponse {
    pub accepted: bool,
    pub busy: bool,
    pub clients: Clients,
}

impl StopResponse {
    pub fn encode(&self) -> [u8; STOP_RESPONSE_SIZE] {
        let mut out = [0; STOP_RESPONSE_SIZE];
        out[0] = 1;
        out[1] = u8::from(self.accepted) | u8::from(self.busy) << 1;
        put(&mut out, 2, &self.clients.committed.to_be_bytes());
        out[4] = self.clients.listed;
        self.clients.put_pids(&mut out, 8);
        out
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != STOP_RESPONSE_SIZE || payload[0] != 1 {
            return None;
        }
        Some(Self {
            accepted: payload[1] & 1 != 0,
            busy: payload[1] & 2 != 0,
            clients: Clients::get(payload, 2, 4, 8)?,
        })
    }
}

/// Joins a prefix and a body, or returns `None` when memory runs out.
fn join(prefix: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(prefix.len() + body.len()).ok()?;
    out.extend_from_slice(prefix);
    out.extend_from_slice(body);
    Some(out)
}

pub fn encode_application_request(token: u64, body: &[u8]) -> Option<Vec<u8>> {
    if token == 0 || body.len() > APPLICATION_PAYLOAD_MAX {
        return None;
    }
    let mut prefix = [0; APPLICATION_REQUEST_PREFIX];
    put(&mut prefix, 0, &token.to_be_bytes());
    put(&mut prefix, 8, &(body.len() as u32).to_be_bytes());
    join(&prefix, body)
}

pub fn decode_application_request(payload: &[u8]) -> Option<(u64, &[u8])> {
    let token = get_u64(payload, 0)?;
    let length = get_u32(payload, 8)? as usize;
    let body = &payload[APPLICATION_REQUEST_PREFIX..];
    (token != 0 && length <= APPLICATION_PAYLOAD_MAX && body.len() == length)
        .then_some((token, body))
}

pub fn encode_application_response(
    token: u64,
    status: u32,
    body: &[u8],
) -> Option<Vec<u8>> {
    if body.len() > APPLICATION_PAYLOAD_MAX {
        return None;
    }
    let mut prefix = [0; APPLICATION_RESPONSE_PREFIX];
    put(&mut prefix, 0, &token.to_be_bytes());
    put(&mut prefix, 8, &status.to_be_bytes());
    put(&mut prefix, 12, &(body.len() as u32).to_be_bytes());
    join(&prefix, body)
}

/// Returns the status and body of the answer to `token`. Only OK has a body.
pub fn decode_application_response(
    payload: &[u8],
    token: u64,
) -> Option<(u32, &[u8])> {
    let status = get_u32(payload, 8)?;
    let length = get_u32(payload, 12)? as usize;
    let body = &payload[APPLICATION_RESPONSE_PREFIX..];
    (get_u64(payload, 0)? == token
        && (application::OK..=application::CANCELLED).contains(&status)
        && length <= APPLICATION_PAYLOAD_MAX
        && body.len() == length
        && (status == application::OK || length == 0))
        .then_some((status, body))
}

/// What to do about a daemon of another build. The conflict text itself is
/// compared byte for byte across builds, so this advice is separate.
pub fn conflict_remedy(active: Option<&StatusResponse>) -> Vec<u8> {
    const HINT: &str = "Usually another editor or agent session (for example \
        Codex or Claude Code) launched a different Mori binary: close it, or \
        point every client at one binary (compare `which -a mori` with each \
        client's MCP config).";
    let Some(active) = active else {
        return format!(
            "Run `mori daemon status` to see the active daemon and the \
             sessions using it. {HINT} `mori daemon stop` retires the daemon \
             once no session uses it."
        )
        .into_bytes();
    };
    let listed = usize::from(active.clients.listed).min(CONTROL_CLIENT_CAP);
    let mut sessions = String::new();
    for (index, pid) in active.clients.pids[..listed].iter().enumerate() {
        let lead = if index == 0 {
            "; CBM sessions using it: pids "
        } else {
            ", "
        };
        let _ = write!(sessions, "{lead}{pid}");
    }
    let committed = usize::from(active.clients.committed);
    if listed > 0 && committed > listed {
        let _ = write!(sessions, " and {} more", committed - listed);
    }
    let mut out = format!("Active daemon: pid {}, version ", active.daemon_pid)
        .into_bytes();
    out.extend_from_slice(text(&active.version));
    let lifetime = if active.permanent {
        "permanent"
    } else {
        "session-managed, exits when its last session closes"
    };
    let stopping = if active.stopping {
        ", already stopping"
    } else {
        ""
    };
    out.extend_from_slice(
        format!(
            ", {lifetime}{stopping}{sessions}. {HINT} `mori daemon stop` \
             retires the daemon once no session uses it."
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
#[path = "wire_test.rs"]
mod tests;
