use super::*;
use crate::daemon_bootstrap::{
    CONNECTED, cbm_daemon_bootstrap_execute, start_test,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

type Ptr = *mut c_void;
#[derive(Default)]
struct App {
    opened: AtomicUsize,
    requests: AtomicUsize,
    request_cancels: AtomicUsize,
    cancelled: AtomicUsize,
    closed: AtomicUsize,
    block_first: bool,
    started: AtomicBool,
    block_open: bool,
    /// Every session takes this long to open.
    slow_open_ms: u64,
    ignore_cancel: bool,
    release: AtomicBool,
}

struct Session {
    app: Ptr,
    cancelled: AtomicBool,
}

fn until(predicate: impl Fn() -> bool) -> bool {
    within(TIMEOUT, predicate)
}
pub(super) fn within(ms: u32, predicate: impl Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms.into());
    while !predicate() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::yield_now();
    }
    true
}

unsafe extern "C" fn open(ctx: Ptr, id: u64, pid: u64) -> Ptr {
    if ctx.is_null() || id == 0 || pid == 0 {
        return null_mut();
    }
    // SAFETY: the test keeps App live until every worker has stopped.
    let app = unsafe { &*ctx.cast::<App>() };
    std::thread::sleep(Duration::from_millis(app.slow_open_ms));
    if app.opened.fetch_add(1, SeqCst) == 1 && app.block_open {
        app.started.store(true, SeqCst);
        if !within(10000, || app.release.load(SeqCst)) {
            return null_mut();
        }
    }
    Box::into_raw(Box::new(Session {
        app: ctx,
        cancelled: AtomicBool::new(false),
    }))
    .cast()
}

unsafe extern "C" fn request(
    ctx: Ptr,
    session: Ptr,
    _token: u64,
    data: *const u8,
    len: u32,
    out: *mut *mut u8,
    size: *mut u32,
) -> u32 {
    // SAFETY: the runtime lends the session and request until return.
    let (app, session) =
        unsafe { (&*ctx.cast::<App>(), &*session.cast::<Session>()) };
    if session.app != ctx
        || out.is_null()
        || size.is_null()
        || (len != 0 && data.is_null())
    {
        return application::HANDLER_ERROR;
    }
    // SAFETY: the worker supplies two writable output slots.
    unsafe {
        out.write(null_mut());
        size.write(0);
    }
    if app.requests.fetch_add(1, SeqCst) == 0 && app.block_first {
        app.started.store(true, SeqCst);
        if !within(10000, || {
            if app.ignore_cancel {
                app.release.load(SeqCst)
            } else {
                session.cancelled.load(SeqCst)
            }
        }) {
            return application::HANDLER_ERROR;
        }
        return application::CANCELLED;
    }
    if len != 0 {
        // SAFETY: data contains len bytes. The worker owns the malloc copy.
        unsafe {
            let copy = libc::malloc(len as usize).cast::<u8>();
            if copy.is_null() {
                return application::HANDLER_ERROR;
            }
            copy.copy_from_nonoverlapping(data, len as usize);
            out.write(copy);
            size.write(len);
        }
    }
    application::OK
}

unsafe extern "C" fn cancel_request(ctx: Ptr, session: Ptr, _token: u64) {
    // SAFETY: the callback borrows a live session and its application.
    unsafe {
        (*session.cast::<Session>()).cancelled.store(true, SeqCst);
        (*ctx.cast::<App>()).request_cancels.fetch_add(1, SeqCst);
    }
}

unsafe extern "C" fn cancel_session(ctx: Ptr, session: Ptr) {
    // SAFETY: the callback borrows a live session and its application.
    unsafe {
        (*session.cast::<Session>()).cancelled.store(true, SeqCst);
        (*ctx.cast::<App>()).cancelled.fetch_add(1, SeqCst);
    }
}

unsafe extern "C" fn close(ctx: Ptr, session: Ptr) {
    // SAFETY: the worker returns the box created by open exactly once.
    unsafe {
        drop(Box::from_raw(session.cast::<Session>()));
        (*ctx.cast::<App>()).closed.fetch_add(1, SeqCst);
    }
}

fn serve(block_first: bool, run: impl FnOnce(&Runtime, &App)) {
    let app = App {
        block_first,
        ..Default::default()
    };
    serve_app(app, run);
}
fn serve_app(app: App, run: impl FnOnce(&Runtime, &App)) {
    let callbacks = RawCallbacks {
        context: std::ptr::from_ref(&app).cast_mut().cast(),
        session_open: Some(open),
        request: Some(request),
        request_cancel: Some(cancel_request),
        session_cancel: Some(cancel_session),
        session_close: Some(close),
    };
    // SAFETY: the service drops before the app, including during unwinding.
    let rt =
        unsafe { Runtime::with_callbacks(5000, false, 8, false, callbacks) };
    run(&rt, &app);
}

impl App {
    fn counts(&self, sessions: usize, requests: usize, cancels: usize) {
        self.session_counts(sessions, requests);
        assert_eq!(self.request_cancels.load(SeqCst), cancels);
    }
    fn session_counts(&self, sessions: usize, requests: usize) {
        assert_eq!(self.opened.load(SeqCst), sessions);
        assert_eq!(self.requests.load(SeqCst), requests);
        assert_eq!(self.cancelled.load(SeqCst), sessions);
        assert_eq!(self.closed.load(SeqCst), sessions);
    }
}

impl Peer {
    fn exchange(
        &self,
        token: Option<u64>,
        input: &[u8],
    ) -> (u32, Vec<u8>, bool) {
        let mut out = null_mut();
        let mut len = 0;
        let mut sent = token.is_some();
        // SAFETY: the peer and input live for the exchange. The response
        // transfers a malloc allocation, which is copied and freed here.
        unsafe {
            let status = match token {
                None => cbm_daemon_runtime_client_application_request(
                    self.0,
                    input.as_ptr(),
                    input.len() as u32,
                    &mut out,
                    &mut len,
                    TIMEOUT,
                ),
                Some(token) => {
                    cbm_daemon_runtime_client_application_request_tagged(
                        self.0,
                        token,
                        input.as_ptr(),
                        input.len() as u32,
                        &mut out,
                        &mut len,
                        &mut sent,
                        TIMEOUT,
                    )
                }
            };
            if status == application::CANCELLED
                || status == application::TRANSPORT_ERROR
            {
                assert!(out.is_null());
            }
            let bytes = if out.is_null() {
                assert_eq!(len, 0);
                Vec::new()
            } else {
                slice::from_raw_parts(out, len as usize).to_vec()
            };
            libc::free(out.cast());
            (status, bytes, sent)
        }
    }
    fn echo(&self, input: &[u8]) {
        let (status, response, _) = self.exchange(None, input);
        assert_eq!(status, application::OK);
        assert_eq!(response, input);
    }
    fn reserve(&self) -> u64 {
        let mut token = 0;
        // SAFETY: self is live and token writable.
        assert!(unsafe {
            cbm_daemon_runtime_client_application_token_reserve(
                self.0, &mut token,
            )
        });
        assert_ne!(token, 0);
        token
    }
    fn cancel(&self, token: u64) -> c_int {
        // SAFETY: self stays live through cancellation.
        unsafe { cbm_daemon_runtime_client_application_cancel(self.0, token) }
    }
}

#[test]
fn binary_echo() {
    serve(false, |rt, app| {
        let (owner, _) = rt.connect();
        owner.echo(b"\x00\x7f\x80\xffcbm\x00\x13");
        assert!(owner.close());
        rt.exited();
        app.counts(1, 1, 0);
    });
}

#[test]
fn presend_cancel() {
    serve(true, |rt, app| {
        let (owner, _) = rt.connect();
        let token = owner.reserve();
        assert_eq!(owner.cancel(token), CANCEL_ACCEPTED);
        let (status, response, _) = owner.exchange(Some(token), b"pre");
        assert_eq!(status, application::CANCELLED);
        assert!(response.is_empty());
        owner.echo(b"next");
        assert!(owner.close());
        rt.exited();
        app.counts(1, 2, 1);
    });
}

#[test]
fn single_reservation() {
    serve(false, |rt, app| {
        let (owner, _) = rt.connect();
        let first = owner.reserve();
        let mut duplicate = u64::MAX;
        // SAFETY: owner stays live, duplicate is writable.
        assert!(!unsafe {
            cbm_daemon_runtime_client_application_token_reserve(
                owner.0,
                &mut duplicate,
            )
        });
        assert_eq!(duplicate, 0);
        assert_eq!(
            owner.exchange(Some(first), b"first"),
            (application::OK, b"first".to_vec(), true)
        );
        let second = owner.reserve();
        assert_eq!(second, first + 1);
        assert_eq!(
            owner.exchange(Some(second), b"second"),
            (application::OK, b"second".to_vec(), true)
        );
        assert!(owner.close());
        rt.exited();
        assert_eq!(app.requests.load(SeqCst), 2);
    });
}

// SAFETY: the runtime serializes exchanges and allows concurrent cancellation.
// Only the owner can consume the peer, after the scoped request thread joins.
unsafe impl Sync for Peer {}

#[test]
fn exact_cancel() {
    serve(true, |rt, app| {
        let (owner, _) = rt.connect();
        let token = owner.reserve();
        std::thread::scope(|scope| {
            let task = scope.spawn(|| owner.exchange(Some(token), b"block"));
            assert!(until(|| app.started.load(SeqCst)));
            assert_eq!(owner.cancel(token + 1), CANCEL_STALE);
            assert_eq!(app.request_cancels.load(SeqCst), 0);
            assert_eq!(owner.cancel(token), CANCEL_ACCEPTED);
            assert!(until(|| app.request_cancels.load(SeqCst) == 1));
            let (status, response, _) = task.join().unwrap();
            assert_eq!(status, application::CANCELLED);
            assert!(response.is_empty());
        });
        assert_eq!(owner.cancel(token), CANCEL_STALE);
        assert_eq!(app.request_cancels.load(SeqCst), 1);
        owner.echo(b"\xde\xad\0\xbe\xef");
        assert!(owner.close());
        rt.exited();
        app.counts(1, 2, 1);
    });
}

impl Peer {
    pub(super) fn begin(&self) -> bool {
        // SAFETY: begin does not consume the peer.
        unsafe { cbm_daemon_runtime_client_close_begin(self.0) }
    }
    pub(super) fn finish(mut self) -> bool {
        let client = std::mem::replace(&mut self.0, null_mut());
        // SAFETY: finish follows begin once all other users have joined.
        unsafe { cbm_daemon_runtime_client_close_finish(client, TIMEOUT) }
    }
}

#[test]
fn late_request() {
    serve(false, |rt, app| {
        let (owner, _) = rt.connect();
        let token = owner.reserve();
        assert!(owner.begin());
        assert!(!owner.begin());
        assert_eq!(
            owner.exchange(Some(token), b"too-late"),
            (application::TRANSPORT_ERROR, vec![], false)
        );
        assert!(owner.finish());
        rt.exited();
        assert_eq!(app.opened.load(SeqCst), 1);
        assert_eq!(app.requests.load(SeqCst), 0);
        assert_eq!(app.cancelled.load(SeqCst), 1);
        assert_eq!(app.closed.load(SeqCst), 1);
    });
}

struct Raw(Connection);
impl Drop for Raw {
    fn drop(&mut self) {
        self.0.close();
    }
}
impl Raw {
    fn open(rt: &Runtime) -> Self {
        let raw = Self(rt.raw());
        assert!(raw.0.send(1, op::HELLO, &hello(&rt.id)));
        assert!(
            !raw.0
                .receive(TIMEOUT)
                .response(op::HELLO)
                .unwrap()
                .is_empty()
        );
        raw
    }
    fn send(&self, token: u64, data: &[u8], declared: u32) {
        let mut payload = token.to_be_bytes().to_vec();
        payload.extend_from_slice(&declared.to_be_bytes());
        payload.extend_from_slice(data);
        assert!(self.0.send(1, op::APPLICATION_REQUEST, &payload));
    }
    fn response(&self, token: u64, status: u32) {
        let reply = self.0.receive(TIMEOUT);
        let payload = reply.response(op::APPLICATION_REQUEST).unwrap();
        assert!(payload.len() >= 16);
        assert_eq!(&payload[..8], &token.to_be_bytes());
        assert_eq!(wire::get_u32(payload, 8), Some(status));
        assert_eq!(
            wire::get_u32(payload, 12),
            Some((payload.len() - 16) as u32)
        );
    }
}

#[test]
fn busy_token() {
    serve(true, |rt, app| {
        let raw = Raw::open(rt);
        raw.send(41, b"block", 5);
        assert!(until(|| app.started.load(SeqCst)));
        raw.send(42, b"busy", 4);
        raw.response(42, application::BUSY);
        assert!(raw.0.send(1, op::APPLICATION_CANCEL, &41u64.to_be_bytes()));
        raw.response(41, application::CANCELLED);
        raw.send(42, b"busy", 4);
        assert_ne!(raw.0.receive(TIMEOUT).status, 1);
        drop(raw);
        rt.exited();
        assert_eq!(app.requests.load(SeqCst), 1);
        assert_eq!(app.request_cancels.load(SeqCst), 1);
    });
}

#[test]
fn malformed_request() {
    serve(true, |rt, app| {
        let (owner, _) = rt.connect();
        let raw = Raw::open(rt);
        raw.send(1, b"first", 5);
        assert!(until(|| app.started.load(SeqCst)));
        raw.send(2, b"busy", 4);
        raw.response(2, application::BUSY);
        raw.send(3, b"xy", 3);
        drop(raw);
        rt.wait_clients(1);
        let input = vec![0x5a; wire::APPLICATION_PAYLOAD_MAX + 1];
        let mut out = std::ptr::dangling_mut();
        let mut len = u32::MAX;
        // SAFETY: the full oversized input is readable and both output slots
        // are writable. The API must clear them even before reserving a token.
        let status = unsafe {
            cbm_daemon_runtime_client_application_request(
                owner.0,
                input.as_ptr(),
                input.len() as u32,
                &mut out,
                &mut len,
                TIMEOUT,
            )
        };
        assert_eq!(status, application::TRANSPORT_ERROR);
        assert!(out.is_null());
        assert_eq!(len, 0);
        owner.echo(b"\xde\xad\0\xbe\xef");
        drop(owner);
        rt.exited();
        assert_eq!(app.opened.load(SeqCst), 2);
        assert_eq!(app.requests.load(SeqCst), 2);
        assert_eq!(app.cancelled.load(SeqCst), 2);
        assert_eq!(app.closed.load(SeqCst), 2);
    });
}

#[test]
fn malformed_cancel() {
    serve(false, |rt, app| {
        let (owner, _) = rt.connect();
        for payload in [&[1, 0, 0, 0, 0, 0, 0][..], &[0; 8]] {
            let raw = Raw::open(rt);
            assert!(raw.0.send(1, op::APPLICATION_CANCEL, payload));
            rt.wait_clients(1);
            assert_ne!(raw.0.receive(TIMEOUT).status, 1);
        }
        owner.echo(b"survive");
        assert!(owner.close());
        rt.exited();
        app.counts(3, 1, 0);
    });
}

struct ReleaseOnDrop<'a>(&'a AtomicBool);
impl Drop for ReleaseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

#[test]
fn provisional_session() {
    serve_app(
        App {
            block_open: true,
            ..Default::default()
        },
        |rt, app| {
            let (owner, _) = rt.connect();
            std::thread::scope(|scope| {
                let parent = &rt.dir;
                let release = ReleaseOnDrop(&app.release);
                let contender = scope.spawn(move || {
                    let ep = Fixture::new(parent);
                    let build = current_build();
                    let mut id = identity(c"2.4.0", A);
                    id.build_fingerprint = build.as_ptr();
                    let (peer, result) = attempt(&ep, &id);
                    peer.is_some() || result.status == CONNECT_ACCEPTED
                });
                assert!(until(|| app.started.load(SeqCst)));
                assert!(owner.close());
                assert_eq!(rt.phase(), 3);
                drop(release);
                assert!(!contender.join().unwrap());
            });
            rt.exited();
            app.counts(2, 0, 0);
        },
    );
}

/// The daemon needs much longer for its first answer than the client's connect
/// limit. The client has to keep waiting. One that hangs up and tries again
/// ends the daemon, because it was the last client, and never gets served.
#[test]
fn slow_first_answer() {
    serve_app(
        App {
            slow_open_ms: 500,
            ..Default::default()
        },
        |rt, app| {
            // SAFETY: both modules mirror the same C record.
            let id = unsafe { &*(&raw const rt.id).cast() };
            let mut config = start_test::config(&rt.ep, id);
            // A replacement cannot start, so losing the daemon fails the test.
            config.executable_path = c"/nonexistent/mori".as_ptr();
            config.connect_timeout_ms = 20;
            config.startup_timeout_ms = 20_000;
            // SAFETY: the config borrows the live fixture, and a connected
            // client belongs to the caller.
            let (status, client) = unsafe {
                let mut result = std::mem::zeroed();
                let status = cbm_daemon_bootstrap_execute(&config, &mut result);
                (status, result.client)
            };
            assert_eq!(status, CONNECTED);
            assert_eq!(app.opened.load(SeqCst), 1);
            let peer = Peer(client.cast());
            peer.echo(b"served");
            assert!(peer.close());
            rt.exited();
            app.counts(1, 1, 0);
        },
    );
}

fn interrupt(check_admission: bool) {
    serve(true, |rt, app| {
        let (owner, _) = rt.connect();
        std::thread::scope(|scope| {
            let task = scope.spawn(|| owner.exchange(None, b"block"));
            assert!(until(|| app.started.load(SeqCst)));
            assert!(owner.begin());
            if check_admission {
                rt.wait_clients(0);
            }
            let (status, bytes, _) = task.join().unwrap();
            assert!(matches!(
                status,
                application::CANCELLED | application::TRANSPORT_ERROR
            ));
            assert!(bytes.is_empty());
        });
        let ack = owner.finish();
        if !check_admission {
            assert!(!ack);
        }
        rt.exited();
        app.session_counts(1, 1);
    });
}

#[test]
fn disconnect_blocked() {
    interrupt(false)
}

#[test]
fn release_admission() {
    interrupt(true)
}

fn uncooperative(
    body: &'static [u8],
    observe: impl FnOnce(&Runtime, Instant),
    check_ack: bool,
) {
    serve_app(
        App {
            block_first: true,
            ignore_cancel: true,
            ..Default::default()
        },
        |rt, app| {
            let (owner, _) = rt.connect();
            std::thread::scope(|scope| {
                let task = scope.spawn(|| owner.exchange(None, body));
                let release = ReleaseOnDrop(&app.release);
                assert!(until(|| app.started.load(SeqCst)));
                let started = Instant::now();
                assert!(owner.begin());
                observe(rt, started);
                drop(release);
                task.join().unwrap();
            });
            let ack = owner.finish();
            if check_ack {
                assert!(!ack);
            }
            rt.exited();
            app.session_counts(1, 1);
        },
    );
}

#[test]
fn bounded_stop() {
    uncooperative(
        b"ignore",
        |rt, _| {
            let start = Instant::now();
            // SAFETY: the runtime still owns its live service and all callbacks.
            assert!(!unsafe { cbm_daemon_runtime_service_stop(rt.service, 50) });
            assert!(start.elapsed() <= Duration::from_secs(5));
            assert_ne!(rt.phase(), 4);
        },
        true,
    );
}

#[test]
fn abandoned_join() {
    use crate::daemon_runtime::seams::{CONTAINMENT_HOOK, JOIN_TIMEOUT_MS};
    static FIRED: AtomicUsize = AtomicUsize::new(0);
    static EXACT: AtomicBool = AtomicBool::new(false);
    JOIN_TIMEOUT_MS.store(150, SeqCst);
    CONTAINMENT_HOOK
        .set(|component| {
            EXACT.store(component == c"application_request_join", SeqCst);
            FIRED.fetch_add(1, SeqCst);
        })
        .unwrap();
    uncooperative(
        b"wedge",
        |_, started| {
            let budget = Duration::from_secs(5);
            let remaining = budget.saturating_sub(started.elapsed());
            assert!(
                within(remaining.as_millis() as u32, || FIRED.load(SeqCst) != 0)
            );
            assert!(started.elapsed() <= budget);
        },
        false,
    );
    assert_eq!(FIRED.load(SeqCst), 1);
    assert!(EXACT.load(SeqCst));
}
