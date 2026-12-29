use super::*;

impl Runtime {
    fn permanent() -> Self {
        Self::configured(5000, false, 8, true)
    }
    fn stop(&self) -> StopResult {
        // SAFETY: self owns the endpoint and identity. All result fields
        // are integers and booleans that can be initialized to zero.
        unsafe {
            let mut result = std::mem::zeroed();
            assert!(cbm_daemon_runtime_request_stop(
                self.ep.0.cast(),
                &self.id,
                TIMEOUT,
                &mut result
            ));
            result
        }
    }
    pub(super) fn wait_clients(&self, n: usize) {
        // SAFETY: the fixture keeps the service live.
        assert!(unsafe {
            cbm_daemon_runtime_service_wait_for_clients(self.service, n, TIMEOUT)
        });
    }
    fn exchange(&self, op: u16, request: &[u8]) -> Vec<u8> {
        let raw = self.raw();
        assert!(raw.send(1, op, request));
        let reply = raw.receive(TIMEOUT);
        raw.close();
        reply.response(op).unwrap().to_vec()
    }
}

#[test]
fn permanent_disconnect() {
    let rt = Runtime::permanent();
    drop(rt.connect());
    // SAFETY: the service, endpoint and identity remain live. A zeroed
    // status record has only integers, arrays and booleans.
    unsafe {
        assert!(!cbm_daemon_runtime_service_wait_exited(rt.service, 300));
        assert_eq!(rt.phase(), 2);
        let mut status = std::mem::zeroed();
        assert!(cbm_daemon_runtime_request_status(
            rt.ep.0.cast(),
            &rt.id,
            TIMEOUT,
            &mut status
        ));
        assert!(status.permanent && !status.stopping);
        assert_eq!(status.committed_clients, 0);
    }
    let stopped = rt.stop();
    assert!(stopped.accepted && !stopped.busy);
    rt.exited();
}

#[test]
fn stop_busy() {
    let rt = Runtime::permanent();
    let (client, hello) = rt.connect();
    let busy = rt.stop();
    assert!(busy.busy && !busy.accepted);
    assert_eq!(busy.committed_clients, 1);
    assert_eq!(busy.client_count, 1);
    assert_eq!(
        u64::from(busy.client_pids[0]),
        hello.authenticated_process_id
    );
    drop(client);
    rt.wait_clients(0);
    let stopped = rt.stop();
    assert!(stopped.accepted && !stopped.busy);
    rt.exited();
}

#[test]
fn control_wire() {
    let rt = Runtime::permanent();
    let (client, _) = rt.connect();
    let request = rt._build.map(|ch| ch.to_ne_bytes()[0]);
    let pid = std::process::id().to_be_bytes();
    let mut status = [0; 121];
    status[..4].copy_from_slice(&[1, 1, 0, 1]);
    status[4..8].copy_from_slice(&pid);
    status[8] = 1;
    status[12..16].copy_from_slice(&pid);
    status[44..108].copy_from_slice(&request[..64]);
    status[109..114].copy_from_slice(b"2.4.0");
    assert_eq!(rt.exchange(10, &request), status);
    assert_eq!(rt.exchange(10, &request[..64]), [0; 121]);
    let mut stop = [0; 40];
    stop[..5].copy_from_slice(&[1, 2, 0, 1, 1]);
    stop[8..12].copy_from_slice(&pid);
    assert_eq!(rt.exchange(11, &request), stop);
    assert_eq!(rt.exchange(10, B.to_bytes_with_nul()), status);
    assert_eq!(rt.exchange(11, B.to_bytes_with_nul()), stop);
    drop(client);
    rt.wait_clients(0);
    let mut idle = [0; 40];
    idle[..2].copy_from_slice(&[1, 1]);
    assert_eq!(rt.exchange(11, &request), idle);
    rt.exited();
}

#[test]
fn unknown_operation() {
    let rt = Runtime::new();
    let (owner, _) = rt.connect();
    let reject = |session: bool, operation| {
        let raw = rt.raw();
        if session {
            assert!(raw.send(1, op::HELLO, &hello(&rt.id)));
            assert!(
                !raw.receive(TIMEOUT).response(op::HELLO).unwrap().is_empty()
            );
        }
        assert!(raw.send(1, operation, &[]));
        let reply = raw.receive(TIMEOUT);
        raw.close();
        assert_eq!(reply.status, -1);
        assert!(reply.payload().is_empty());
    };
    for op in [0, 2, 4, 5, 6, 9, 12, u16::MAX] {
        reject(false, op);
    }
    for op in [0, 1, 2, 3, 4, 8, 10, 11, 12, u16::MAX] {
        reject(true, op);
    }
    rt.wait_clients(1);
    assert!(owner.answers());
    drop(owner);
    rt.exited();
}

fn capacity(hello_first: bool) {
    use crate::daemon_runtime::seams;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    static SENT: AtomicBool = AtomicBool::new(false);
    static REJECTED: AtomicBool = AtomicBool::new(false);
    static ORDERED: AtomicBool = AtomicBool::new(false);
    fn wait(flag: &AtomicBool) {
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(TIMEOUT.into());
        while !flag.load(SeqCst) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        ORDERED.store(flag.load(SeqCst), SeqCst);
    }
    seams::HOLD_PEERS.store(true, SeqCst);
    let rt = Runtime::configured(5000, false, 2, false);
    let slow = rt.raw();
    // SAFETY: the service is live for both connection count checks.
    let one = || {
        assert!(unsafe {
            cbm_daemon_runtime_service_wait_for_connections(
                rt.service, 1, TIMEOUT,
            )
        })
    };
    one();
    let (accepted, _) = rt.connect();
    // The accept loop can answer an overflow connection before its first
    // write. Force each ordering in its own nextest process.
    let hook: fn(HelloPoint) = if hello_first {
        |point| match point {
            HelloPoint::ClientSent => SENT.store(true, SeqCst),
            HelloPoint::DaemonRejecting => wait(&SENT),
            _ => {}
        }
    } else {
        |point| match point {
            HelloPoint::DaemonRejected => REJECTED.store(true, SeqCst),
            HelloPoint::ClientConnected => wait(&REJECTED),
            _ => {}
        }
    };
    seams::HELLO_HOOK.set(hook).unwrap();
    let (overflow, result) = attempt(&rt.ep, &rt.id);
    assert!(ORDERED.load(SeqCst));
    assert!(overflow.is_none());
    assert_eq!(result.status, CONNECT_REJECTED);
    assert!(message(&result).contains("capacity"));
    // SAFETY: the service owns both connections.
    assert_eq!(
        unsafe { cbm_daemon_runtime_service_active_connections(rt.service) },
        2
    );
    assert_eq!(rt.clients(), 1);
    slow.close();
    one();
    drop(accepted);
    rt.exited();
    let (retry, result) = attempt_with_timeout(&rt.ep, &rt.id, 100);
    assert!(retry.is_none());
    assert!(matches!(result.status, 0 | CONNECT_REJECTED));
    assert_eq!(rt.clients(), 0);
    assert!(matches!(rt.phase(), 3 | 4));
}

#[test]
fn hello_before_rejection() {
    capacity(true)
}

#[test]
fn rejection_before_hello() {
    capacity(false)
}

#[test]
fn extended_identity() {
    let rt = Runtime::new();
    let raw = rt.raw();
    let mut request = hello(&rt.id).to_vec();
    request.extend_from_slice(&(u64::MAX - 1).to_ne_bytes());
    request.extend_from_slice(&u64::MAX.to_ne_bytes());
    // The peer may close on the oversized header before the payload write.
    if raw.send(1, op::HELLO, &request) {
        assert_ne!(raw.receive(TIMEOUT).status, 1);
    }
    rt.wait_clients(0);
    raw.close();
    let (owner, result) = rt.connect();
    assert_eq!(
        result.authenticated_process_id,
        u64::from(std::process::id())
    );
    assert_ne!(result.client_id, u64::MAX - 1);
    drop(owner);
    rt.exited();
}
