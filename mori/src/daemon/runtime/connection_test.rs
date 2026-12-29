use super::super::{
    native::{RawCallbacks, ServiceConfig},
    service::*,
};
use super::*;
use crate::{
    daemon_bootstrap::start_test::{A, Fixture, current_build},
    daemon_test::TempDir,
};
use std::{
    ffi::CString,
    ptr::{null, null_mut},
};

const TIMEOUT: u32 = 2000;
const B: &CStr =
    c"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Runtime {
    service: *mut Handle,
    ep: Fixture,
    id: Identity,
    _build: Box<[c_char; 65]>,
    _path: CString,
    dir: TempDir,
}

fn identity(version: &'static CStr, build: &'static CStr) -> Identity {
    Identity {
        semantic_version: version.as_ptr(),
        build_fingerprint: build.as_ptr(),
        cache_fingerprint: null(),
        protocol_abi: 3,
    }
}

impl Runtime {
    fn new() -> Self {
        Self::start(5000, false)
    }
    fn start(lease: u64, cache: bool) -> Self {
        Self::configured(lease, cache, 8, false)
    }
    fn configured(
        lease: u64,
        cache: bool,
        max_clients: u32,
        permanent: bool,
    ) -> Self {
        // SAFETY: a zeroed application has no callbacks or context.
        unsafe {
            Self::with_callbacks(
                lease,
                cache,
                max_clients,
                permanent,
                std::mem::zeroed(),
            )
        }
    }
    unsafe fn with_callbacks(
        lease: u64,
        cache: bool,
        max_clients: u32,
        permanent: bool,
        application: RawCallbacks,
    ) -> Self {
        let dir = TempDir::new();
        let ep = Fixture::new(&dir);
        let path = dir.path("conflicts.ndjson");
        let build = Box::new(current_build());
        let mut id = identity(c"2.4.0", A);
        id.build_fingerprint = build.as_ptr();
        if cache {
            id.cache_fingerprint = A.as_ptr();
        }
        let config = ServiceConfig {
            endpoint: ep.0.cast(),
            identity: id,
            conflict_log_path: path.as_ptr(),
            conflict_log_cap_bytes: 65536,
            max_clients,
            lease_timeout_ms: lease,
            request_timeout_ms: TIMEOUT,
            shutdown_timeout_ms: TIMEOUT,
            permanent,
            application,
        };
        // SAFETY: Runtime owns the borrowed endpoint and strings through shutdown.
        let service =
            unsafe { fixture::cbm_daemon_runtime_service_start(&config) };
        assert!(!service.is_null());
        Self {
            service,
            ep,
            id,
            _build: build,
            _path: path,
            dir,
        }
    }
    fn connect(&self) -> (Peer, ConnectResult) {
        connect(&self.ep, &self.id)
    }
    fn raw(&self) -> Connection {
        // SAFETY: the fixture owns the endpoint.
        unsafe { Connection::connect(self.ep.0.cast(), TIMEOUT) }.unwrap()
    }
    fn exited(&self) {
        // SAFETY: service stays live through this wait.
        assert!(unsafe {
            cbm_daemon_runtime_service_wait_exited(self.service, TIMEOUT)
        });
    }
    fn clients(&self) -> usize {
        // SAFETY: the count is copied out of a live service.
        unsafe { cbm_daemon_runtime_service_active_clients(self.service) }
    }
    fn phase(&self) -> u32 {
        // SAFETY: the service is only freed in Drop.
        unsafe { cbm_daemon_runtime_service_state(self.service) }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: this fixture is the only owner of the service.
        unsafe {
            if self.phase() != 4 {
                assert!(cbm_daemon_runtime_service_stop(self.service, TIMEOUT));
            }
            assert!(cbm_daemon_runtime_service_free(self.service));
        }
    }
}

struct Peer(*mut Client);
impl Peer {
    fn answers(&self) -> bool {
        let mut bytes = null_mut();
        let mut size = 0;
        // SAFETY: the client is live, the request contains one byte and
        // the runtime transfers a malloc response or null.
        unsafe {
            let status = cbm_daemon_runtime_client_application_request(
                self.0,
                b"?".as_ptr(),
                1,
                &mut bytes,
                &mut size,
                TIMEOUT,
            );
            libc::free(bytes.cast());
            status != 0
        }
    }
    fn close(mut self) -> bool {
        let client = std::mem::replace(&mut self.0, null_mut());
        // SAFETY: transferring the unique client handle.
        unsafe { cbm_daemon_runtime_client_close(client, TIMEOUT) }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: no explicit close has consumed this handle.
            unsafe {
                cbm_daemon_runtime_client_close(self.0, TIMEOUT);
            }
        }
    }
}

fn attempt(ep: &Fixture, id: &Identity) -> (Option<Peer>, ConnectResult) {
    attempt_with_timeout(ep, id, TIMEOUT)
}
fn attempt_with_timeout(
    ep: &Fixture,
    id: &Identity,
    timeout: u32,
) -> (Option<Peer>, ConnectResult) {
    // SAFETY: both handles live for the call. ConnectResult is a C record
    // of numbers and inline character arrays.
    unsafe {
        let mut result = std::mem::zeroed();
        let client = cbm_daemon_runtime_client_connect(
            ep.0.cast(),
            id,
            timeout,
            &mut result,
        );
        ((!client.is_null()).then(|| Peer(client)), result)
    }
}

fn connect(ep: &Fixture, id: &Identity) -> (Peer, ConnectResult) {
    let (peer, result) = attempt(ep, id);
    assert_eq!(result.status, CONNECT_ACCEPTED);
    (peer.unwrap(), result)
}

fn hello(id: &Identity) -> [u8; 133] {
    let mut bytes = [0; 133];
    // SAFETY: id borrows live strings and bytes holds a full hello.
    assert!(unsafe { cbm_daemon_runtime_hello_request_encode(&mut bytes, id) });
    bytes
}

#[test]
fn connection_identity() {
    let rt = Runtime::new();
    let (peer, result) = rt.connect();
    assert_eq!(result.hello_status, HELLO_COMPATIBLE);
    assert_ne!(result.client_id, 0);
    let pid = u64::from(std::process::id());
    assert_eq!(result.authenticated_process_id, pid);
    // SAFETY: both handles stay live for these lookups.
    unsafe {
        assert_eq!(cbm_daemon_runtime_client_id(peer.0), result.client_id);
        assert_eq!(cbm_daemon_runtime_client_process_id(peer.0), pid);
        assert_eq!(
            cbm_daemon_runtime_service_client_process_id(
                rt.service,
                result.client_id
            ),
            pid
        );
    }
    assert!(peer.close());
    rt.exited();
}

#[test]
fn unexpected_payload() {
    let rt = Runtime::new();
    let (owner, _) = rt.connect();
    let raw = rt.raw();
    assert!(raw.send(1, op::HELLO, &hello(&rt.id)));
    let answer = raw.receive(TIMEOUT);
    assert_eq!(
        wire::get_u32(answer.response(op::HELLO).unwrap(), 0),
        Some(CONNECT_ACCEPTED)
    );
    assert!(raw.send(2, op::APPLICATION_REQUEST, &[0xde, 0xad, 0xbe, 0xef]));
    // SAFETY: the fixture owns the service.
    assert!(unsafe {
        cbm_daemon_runtime_service_wait_for_clients(rt.service, 1, TIMEOUT)
    });
    assert_ne!(raw.receive(TIMEOUT).status, 1);
    raw.close();
    assert!(owner.answers());
    assert!(owner.close());
    rt.exited();
}

#[test]
fn malformed_activation() {
    let rt = Runtime::new();
    let (owner, _) = rt.connect();
    let mut request = [0; 137];
    request[..4].copy_from_slice(&2u32.to_be_bytes());
    assert_eq!(
        (
            op::ACTIVATION_SHUTDOWN,
            wire::ACTIVATION_REQUEST_SIZE,
            wire::ACTIVATION_RESPONSE_SIZE
        ),
        (8, 137, 24)
    );
    request[4..].copy_from_slice(&hello(&Identity {
        protocol_abi: 1,
        ..rt.id
    }));
    let reject = |bytes: &[u8]| {
        let raw = rt.raw();
        assert!(raw.send(1, 8, bytes));
        let reply = raw.receive(TIMEOUT);
        raw.close();
        let payload = reply.response(8).unwrap();
        assert_eq!(payload.len(), 24);
        assert_eq!(wire::get_u32(payload, 0), Some(1));
        assert_eq!(wire::get_u32(payload, 4), Some(0));
    };
    reject(&request[..136]);
    request[..4].copy_from_slice(&99u32.to_be_bytes());
    reject(&request);
    request[..4].copy_from_slice(&2u32.to_be_bytes());
    request[4..8].copy_from_slice(&2u32.to_be_bytes());
    reject(&request);
    assert_eq!(rt.phase(), 2);
    assert_eq!(rt.clients(), 1);
    // SAFETY: the service remains live while the rejected peers depart.
    assert!(unsafe {
        cbm_daemon_runtime_service_wait_for_connections(rt.service, 1, TIMEOUT)
    });
    assert!(owner.answers());
    assert!(owner.close());
    rt.exited();
}

fn subprocess(image: &std::path::Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(image);
    cmd.args([
        "--exact",
        std::thread::current().name().unwrap(),
        "--nocapture",
    ])
    .env_clear();
    cmd
}

fn activate(
    ep: &Fixture,
    id: &Identity,
    action: u32,
    timeout: u32,
) -> ActivationResult {
    // SAFETY: the fixture and identity live through the request. The result
    // holds a boolean and two counters, all valid when zeroed.
    unsafe {
        let mut result = std::mem::zeroed();
        assert!(cbm_daemon_runtime_request_activation_shutdown(
            ep.0.cast(),
            id,
            action,
            timeout,
            &mut result
        ));
        assert!(result.accepted);
        result
    }
}

#[test]
fn activation_snapshot() {
    if std::env::var_os("MORI_ACTIVATION").is_none() {
        let out = subprocess(&std::env::current_exe().unwrap())
            .env("MORI_ACTIVATION", "1")
            .output()
            .unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{log}");
        assert!(
            log.lines().any(|line| [
                "daemon.activation_shutdown",
                "requester_pid",
                "requester_build",
                "action",
                "active_clients",
                "active_connections"
            ]
            .iter()
            .all(|part| line.contains(part))),
            "{log}"
        );
        return;
    }
    let rt = Runtime::new();
    let (first, _) = rt.connect();
    let (second, _) = rt.connect();
    let result = activate(&rt.ep, &rt.id, 2, TIMEOUT);
    assert_eq!(result.active_clients, 2);
    assert_eq!(result.active_connections, 2);
    assert!(!first.answers());
    assert!(!second.answers());
    drop((first, second));
    rt.exited();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn activation_other_build() {
    other_build(true);
}

#[cfg(target_os = "linux")]
#[test]
fn hello_other_build() {
    other_build(false);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn other_build(activation: bool) {
    if let Some(parent) = std::env::var_os("MORI_PARENT") {
        let parent = CString::new(parent.as_encoded_bytes()).unwrap();
        // SAFETY: the endpoint copies the parent path and is owned by Fixture.
        let ep = Fixture(unsafe {
            crate::daemon_bootstrap::cbm_daemon_bootstrap_endpoint_new(
                parent.as_ptr(),
            )
        });
        assert!(!ep.0.is_null());
        let build = current_build();
        assert_ne!(
            build.map(|ch| ch.to_ne_bytes()[0])[..64].as_ref(),
            std::env::var("MORI_ORIGINAL").unwrap().as_bytes()
        );
        let mut id = identity(if activation { c"9.9.9" } else { c"2.5.0" }, B);
        id.build_fingerprint = build.as_ptr();
        if activation {
            activate(&ep, &id, 1, 60000);
        } else {
            let (client, result) = attempt_with_timeout(&ep, &id, 60000);
            assert_eq!(result.status, CONNECT_ACCEPTED);
            assert_eq!(result.hello_status, HELLO_COMPATIBLE);
            let mut client = client.unwrap();
            let raw = std::mem::replace(&mut client.0, null_mut());
            // SAFETY: the copied-image client owns this handle exclusively.
            assert!(unsafe { cbm_daemon_runtime_client_close(raw, 60000) });
        }
        return;
    }
    let dir = TempDir::new();
    let image = dir.0.join("activation");
    std::fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&image)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
    }
    #[cfg(target_os = "macos")]
    assert!(
        std::process::Command::new("/usr/bin/codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--timestamp=none",
                "--identifier",
                "org.deusdata.cbm.foreign-test"
            ])
            .arg(&image)
            .status()
            .unwrap()
            .success()
    );
    let rt = Runtime::new();
    let owner = activation.then(|| rt.connect().0);
    assert!(
        subprocess(&image)
            .env("MORI_PARENT", &rt.dir.0)
            .env("MORI_ORIGINAL", rt.build())
            .status()
            .unwrap()
            .success()
    );
    if let Some(owner) = owner {
        assert!(!owner.answers());
    }
    rt.exited();
}

impl Runtime {
    fn build(&self) -> &str {
        // SAFETY: current_build wrote a terminated fingerprint to this buffer.
        unsafe { CStr::from_ptr(self._build.as_ptr()) }
            .to_str()
            .unwrap()
    }
}

#[test]
fn rendezvous_layout() {
    let build = current_build();
    let mut id = identity(c"2.4.0", A);
    id.build_fingerprint = build.as_ptr();
    let bytes = hello(&id);
    assert_eq!(
        (wire::HELLO_REQUEST_SIZE, wire::HELLO_RESPONSE_SIZE),
        (133, 798)
    );
    assert_eq!(
        (wire::VERSION_CAP, wire::BUILD_CAP, wire::MESSAGE_CAP),
        (64, 65, 512)
    );
    assert_eq!(&bytes[..4], &3u32.to_be_bytes());
    assert_eq!(&bytes[4..10], b"2.4.0\0");
    assert!(bytes[10..68].iter().all(|b| *b == 0));
    assert_eq!(&bytes[68..], &build.map(|ch| ch.to_ne_bytes()[0]));
    id.cache_fingerprint = A.as_ptr();
    assert_eq!(bytes, hello(&id));
}

#[test]
fn future_protocol() {
    let rt = Runtime::new();
    let (owner, _) = rt.connect();
    let mut future = identity(c"9.0.0-future-wire-v2", B);
    future.protocol_abi = 1003;
    let raw = rt.raw();
    assert!(raw.send(1, op::HELLO, &hello(&future)));
    let reply = raw.receive(TIMEOUT);
    raw.close();
    let bytes = reply.response(op::HELLO).unwrap();
    assert_eq!(bytes.len(), 798);
    assert_eq!(wire::get_u32(bytes, 0), Some(CONNECT_CONFLICT));
    assert_eq!(wire::get_u32(bytes, 4), Some(HELLO_PROTOCOL_CONFLICT));
    let field = |range: std::ops::Range<usize>| {
        let data = &bytes[range.clone()];
        assert!(data.iter().skip_while(|b| **b != 0).all(|b| *b == 0));
        CStr::from_bytes_until_nul(&bytes[range])
            .unwrap()
            .to_str()
            .unwrap()
    };
    assert_eq!(field(28..92), "2.4.0");
    assert_eq!(field(92..157), rt.build());
    assert_eq!(field(157..221), "9.0.0-future-wire-v2");
    assert_eq!(field(221..286), B.to_str().unwrap());
    assert_eq!(
        field(286..798),
        "this client (Mori 9.0.0-future-wire-v2, daemon protocol 1003) cannot use the running daemon (Mori 2.4.0, daemon protocol 3). Run `mori daemon stop`, then retry."
    );
    let log =
        std::fs::read_to_string(rt.dir.0.join("conflicts.ndjson")).unwrap();
    for expected in [
        "\"reason\":\"protocol_abi\"",
        rt.build(),
        B.to_str().unwrap(),
    ] {
        assert!(log.contains(expected));
    }
    drop(owner);
    rt.exited();
}

#[test]
fn shared_endpoint() {
    let rt = Runtime::new();
    let other = Fixture::new(&rt.dir);
    assert_eq!(rt.ep.address(), other.address());
    let (first, a) = rt.connect();
    let (second, b) = connect(&other, &rt.id);
    assert_ne!(a.client_id, b.client_id);
    assert_eq!(rt.clients(), 2);
    drop(first);
    // SAFETY: the runtime owns the service while the other client is connected.
    assert!(unsafe {
        cbm_daemon_runtime_service_wait_for_clients(rt.service, 1, TIMEOUT)
    });
    drop(second);
    rt.exited();
}

fn message(result: &ConnectResult) -> &str {
    CStr::from_bytes_until_nul(&result.message)
        .unwrap()
        .to_str()
        .unwrap()
}

#[test]
fn cache_match() {
    let rt = Runtime::start(5000, true);
    let other = Identity {
        cache_fingerprint: A.as_ptr(),
        ..identity(c"2.5.0", B)
    };
    let (shared, result) = connect(&rt.ep, &other);
    let (refused, conflict) = attempt(
        &rt.ep,
        &Identity {
            cache_fingerprint: B.as_ptr(),
            ..rt.id
        },
    );
    assert!(shared.answers());
    assert_eq!(message(&result), "");
    assert!(refused.is_none());
    assert_eq!(conflict.status, CONNECT_CONFLICT);
    assert_eq!(conflict.hello_status, HELLO_CACHE_CONFLICT);
    assert!(message(&conflict).contains("different cache directory"));
}

fn protocol_conflict(rt: &Runtime, version: &'static CStr) -> ConnectResult {
    let (refused, result) = attempt(
        &rt.ep,
        &Identity {
            protocol_abi: 4,
            ..identity(version, B)
        },
    );
    assert!(refused.is_none());
    assert_eq!(result.status, CONNECT_CONFLICT);
    assert_eq!(result.hello_status, HELLO_PROTOCOL_CONFLICT);
    result
}

#[test]
fn protocol_log() {
    let rt = Runtime::new();
    let (owner, _) = rt.connect();
    let result = protocol_conflict(&rt, c"2.5.0");
    assert_eq!(
        message(&result),
        "this client (Mori 2.5.0, daemon protocol 4) cannot use the running daemon (Mori 2.4.0, daemon protocol 3). Run `mori daemon stop`, then retry."
    );
    assert_eq!(rt.clients(), 1);
    let log =
        std::fs::read_to_string(rt.dir.0.join("conflicts.ndjson")).unwrap();
    for expected in [
        "daemon.version_conflict",
        "\"reason\":\"protocol_abi\"",
        rt.build(),
        B.to_str().unwrap(),
    ] {
        assert!(log.contains(expected));
    }
    drop(owner);
    rt.exited();
}

#[test]
fn fallback_log() {
    if std::env::var_os("MORI_OBSTRUCT").is_none() {
        let out = subprocess(&std::env::current_exe().unwrap())
            .env("MORI_OBSTRUCT", "1")
            .output()
            .unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(
            out.status.success()
                && log.contains("daemon.conflict_log_append_failed"),
            "{log}"
        );
        return;
    }
    use std::os::unix::fs::DirBuilderExt;
    let rt = Runtime::new();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(rt.dir.0.join("conflicts.ndjson"))
        .unwrap();
    let (owner, _) = rt.connect();
    protocol_conflict(&rt, c"2.4.0");
    drop(owner);
    rt.exited();
}

#[test]
fn last_disconnect() {
    let rt = Runtime::new();
    drop(rt.connect());
    assert!(matches!(rt.phase(), 3 | 4));
    rt.exited();
}

fn pending_hello(linger: u32) {
    super::super::seams::LINGER_MS
        .store(linger, std::sync::atomic::Ordering::SeqCst);
    let rt = Runtime::new();
    let (client, _) = rt.connect();
    let pending = rt.raw();
    // SAFETY: the service stays live until the pending socket closes.
    assert!(unsafe {
        cbm_daemon_runtime_service_wait_for_connections(rt.service, 2, TIMEOUT)
    });
    drop(client);
    if linger == 0 {
        rt.exited();
    } else {
        assert_eq!(rt.phase(), 2);
        // SAFETY: the runtime still owns the service.
        unsafe { cbm_daemon_runtime_service_reconcile_lifetime(rt.service) };
        assert_eq!(rt.phase(), 2);
    }
    pending.close();
}

#[test]
fn mid_hello() {
    pending_hello(600000)
}

#[test]
fn linger_expires() {
    pending_hello(0)
}

#[test]
fn idle_client() {
    let rt = Runtime::start(20, false);
    let (owner, _) = rt.connect();
    // The idle interval itself is the input, three times the lease.
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(rt.clients(), 1);
    assert!(owner.answers());
    drop(owner);
    rt.exited();
}

#[path = "control_test.rs"]
mod control_test;

#[path = "application_test.rs"]
mod application_test;

#[path = "peer_test.rs"]
mod peer_test;
