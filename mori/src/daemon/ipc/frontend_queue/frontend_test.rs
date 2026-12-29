use super::*;
use crate::{
    daemon_bootstrap::start_test::{
        A, Fixture, config, current_build, identity,
    },
    daemon_runtime::native::{Identity, RawCallbacks, ServiceConfig},
    daemon_test::TempDir,
};
use std::{
    ffi::CStr,
    fs::File,
    io::Write,
    os::fd::{FromRawFd, IntoRawFd},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    thread,
    time::Instant,
};

const TIMEOUT: u32 = 30_000;
const REQUEST: &str =
    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";
const FOLLOWUP: &str =
    "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n";

#[derive(Default)]
struct App {
    requests: AtomicUsize,
    opened: AtomicUsize,
    cancelled: [AtomicUsize; 2],
    started: AtomicBool,
    answered: AtomicBool,
    total_cancelled: AtomicUsize,
    release: AtomicBool,
}

struct TestSession {
    index: usize,
    cancelled: AtomicBool,
}

unsafe extern "C" fn open(ctx: Native, id: u64, pid: u64) -> Native {
    if ctx.is_null() || id == 0 || pid == 0 {
        return std::ptr::null_mut();
    }
    // SAFETY: the fixture holds App through service shutdown.
    let app = unsafe { &*ctx.cast::<App>() };
    Box::into_raw(Box::new(TestSession {
        index: app.opened.fetch_add(1, SeqCst),
        cancelled: AtomicBool::new(false),
    }))
    .cast()
}

unsafe extern "C" fn request(
    ctx: Native,
    session: Native,
    _: u64,
    data: *const u8,
    len: u32,
    response: *mut *mut u8,
    size: *mut u32,
) -> u32 {
    // SAFETY: the runtime lends the session, callback state, input and both outputs.
    let (app, session) = unsafe {
        *response = std::ptr::null_mut();
        *size = 0;
        (&*ctx.cast::<App>(), &*session.cast::<TestSession>())
    };
    if app.requests.fetch_add(1, SeqCst) == 0 {
        app.started.store(true, SeqCst);
        let deadline = Instant::now() + Duration::from_secs(90);
        while !app.release.load(SeqCst) && !session.cancelled.load(SeqCst) {
            if Instant::now() >= deadline {
                return 5;
            }
            thread::yield_now();
        }
        if session.cancelled.load(SeqCst) {
            return 6;
        }
    }
    if len == 0 {
        return 1;
    }
    // SAFETY: the request spans len bytes. The runtime frees the malloc copy.
    unsafe {
        let bytes = std::slice::from_raw_parts(data, len as usize);
        if bytes[0] == 1 {
            return 1;
        }
        let reply = bytes.strip_prefix(&[2]).unwrap_or(bytes);
        let out = libc::malloc(reply.len()).cast::<u8>();
        if out.is_null() {
            return 5;
        }
        out.copy_from_nonoverlapping(reply.as_ptr(), reply.len());
        *response = out;
        *size = reply.len() as u32;
        app.answered.store(true, SeqCst);
    }
    1
}

unsafe extern "C" fn cancel_request(_: Native, session: Native, _: u64) {
    // SAFETY: session_open supplied this handle and close runs after cancellation.
    unsafe { &*session.cast::<TestSession>() }
        .cancelled
        .store(true, SeqCst);
}

unsafe extern "C" fn cancel_session(ctx: Native, session: Native) {
    // SAFETY: the runtime holds both callback inputs through cancellation.
    unsafe {
        cancel_request(ctx, session, 0);
        let app = &*ctx.cast::<App>();
        let index = (*session.cast::<TestSession>()).index;
        app.total_cancelled.fetch_add(1, SeqCst);
        if let Some(count) = app.cancelled.get(index) {
            count.fetch_add(1, SeqCst);
        }
    }
}

unsafe extern "C" fn close(_: Native, session: Native) {
    // SAFETY: close consumes the unique allocation returned by open.
    unsafe {
        drop(Box::from_raw(session.cast::<TestSession>()));
    }
}

unsafe extern "C" {
    fn cbm_daemon_runtime_service_start(config: *const ServiceConfig) -> Native;
    fn cbm_daemon_runtime_service_state(service: Native) -> c_int;
    fn cbm_daemon_runtime_service_wait_exited(
        service: Native,
        timeout_ms: u32,
    ) -> bool;
    fn cbm_daemon_runtime_service_stop(service: Native, timeout_ms: u32)
    -> bool;
    fn cbm_daemon_runtime_service_free(service: Native) -> bool;
    fn cbm_daemon_runtime_client_connect(
        endpoint: *const c_void,
        identity: *const c_void,
        timeout_ms: u32,
        result: *mut crate::daemon_bootstrap::ConnectResult,
    ) -> Native;
}

struct Service<'a>(Native, std::marker::PhantomData<&'a App>);
impl<'a> Service<'a> {
    fn start(
        endpoint: &'a Fixture,
        build: &'a [c_char; 65],
        log: &'a CStr,
        app: &'a App,
        lease_timeout_ms: u64,
    ) -> Self {
        let cfg = ServiceConfig {
            endpoint:endpoint.0.cast(),
            identity:Identity {
                semantic_version:c"2.4.0".as_ptr(),build_fingerprint:build.as_ptr(),
                cache_fingerprint:c"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".as_ptr(),
                protocol_abi:3,
            },
            conflict_log_path:log.as_ptr(),conflict_log_cap_bytes:65536,max_clients:4,
            lease_timeout_ms,request_timeout_ms:TIMEOUT,shutdown_timeout_ms:TIMEOUT,permanent:false,
            application: RawCallbacks {
                context:std::ptr::from_ref(app).cast_mut().cast(),session_open:Some(open),request:Some(request),
                request_cancel:Some(cancel_request),session_cancel:Some(cancel_session),session_close:Some(close),
            }
        };
        // SAFETY: the service borrows the endpoint, build, log and app until Drop.
        let handle = unsafe { cbm_daemon_runtime_service_start(&cfg) };
        assert!(!handle.is_null());
        Self(handle, std::marker::PhantomData)
    }
}
impl Drop for Service<'_> {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the live service handle.
        unsafe {
            if cbm_daemon_runtime_service_state(self.0) != 4 {
                assert!(cbm_daemon_runtime_service_stop(self.0, TIMEOUT));
            }
            assert!(cbm_daemon_runtime_service_wait_exited(self.0, 0));
            assert!(cbm_daemon_runtime_service_free(self.0));
        }
    }
}

fn connect(cfg: &SessionConfig) -> Native {
    // SAFETY: the fixture owns a live endpoint and identity and the result
    // contains only integers and byte arrays.
    unsafe {
        let mut result = zeroed();
        let client = cbm_daemon_runtime_client_connect(
            cfg.bootstrap.endpoint,
            cfg.bootstrap.identity.cast(),
            TIMEOUT,
            &mut result,
        );
        assert!(!client.is_null());
        assert_eq!(result.status, 1);
        client
    }
}

fn wait_for(ready: impl FnMut() -> bool) {
    wait_within(TIMEOUT, ready)
}

fn wait_within(ms: u32, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(ms.into());
    while !ready() {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Overflow,
    Eof,
    Retry,
    Cancel,
    CleanEof,
}

fn write_input(mode: Mode, mut input: File, app: &App) {
    use super::super::test_seams::routed_cancellations as routed;
    use Mode::*;
    match mode {
        Overflow | Eof => {
            writeln!(input,r#"{{"jsonrpc":"2.0","id":1,"method":"test/block","params":{{}}}}"#).unwrap();
            wait_for(|| app.started.load(SeqCst));
            if mode == Overflow {
                for id in 2..=33 {
                    writeln!(input,r#"{{"jsonrpc":"2.0","id":{id},"method":"test/queued","params":{{}}}}"#).unwrap();
                }
                drop(input);
                app.release.store(true, SeqCst);
            }
        }
        Retry | Cancel | CleanEof => {
            input.write_all(REQUEST.as_bytes()).unwrap();
            if mode != Retry {
                wait_for(|| app.started.load(SeqCst));
            }
            if mode == CleanEof {
                drop(input);
                wait_for(|| STOPPING.load(SeqCst));
                app.release.store(true, SeqCst);
                return;
            }
            if mode == Cancel {
                let before = routed();
                writeln!(input,r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":1}}}}"#).unwrap();
                wait_for(|| routed() > before);
                app.release.store(true, SeqCst);
                input.write_all(FOLLOWUP.as_bytes()).unwrap();
            }
            wait_for(|| app.requests.load(SeqCst) == 2);
        }
    }
}

pub(super) static STOPPING: AtomicBool = AtomicBool::new(false);

fn run(mode: Mode) {
    use Mode::*;
    let recovery = matches!(mode, Retry | Cancel | CleanEof);
    if recovery && std::env::var_os("MORI_RECOVERY").is_none() {
        let status =
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env("MORI_RECOVERY", "1")
                .status()
                .unwrap();
        assert!(status.success());
        return;
    }
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let log = dir.path("conflicts.ndjson");
    let root = dir.path("");
    let build = current_build();
    let mut id = identity(A);
    id.build_fingerprint = build.as_ptr();
    let mut bootstrap = config(&endpoint, &id);
    bootstrap.executable_path = c"unused".as_ptr();
    bootstrap.connect_timeout_ms = TIMEOUT;
    bootstrap.startup_timeout_ms = if recovery { 45000 } else { TIMEOUT };
    let cfg = SessionConfig {
        bootstrap,
        session_root: root.as_ptr(),
        allowed_root: null(),
        tool_profile: 0,
        ui_update_mask: 0,
        ui_enabled: false,
        ui_port: 0,
    };
    let app = App::default();
    app.release.store(mode == Retry, SeqCst);
    let start = || Service::start(&endpoint, &build, &log, &app, 5000);
    let mut service = start();
    let client = connect(&cfg);
    if recovery {
        drop(service);
        service = start();
    }
    let (read, write) = std::io::pipe().unwrap();
    let output = dir.path("output");
    // SAFETY: fdopen takes ownership of the pipe reader and fopen returns
    // a private stream. The frontend consumes the client and borrows both streams.
    unsafe {
        let input = libc::fdopen(read.into_raw_fd(), c"r".as_ptr());
        let output = libc::fopen(output.as_ptr(), c"w+".as_ptr());
        assert!(!input.is_null() && !output.is_null());
        thread::scope(|scope| {
            let writer = File::from_raw_fd(write.into_raw_fd());
            scope.spawn(|| write_input(mode, writer, &app));
            assert_eq!(
                cbm_daemon_frontend_mcp_run(
                    client,
                    &cfg,
                    input.cast(),
                    output.cast()
                ),
                0
            );
        });
        assert_eq!(libc::fclose(input), 0);
        assert_eq!(libc::fclose(output), 0);
    }
    let response = std::fs::read_to_string(dir.0.join("output")).unwrap();
    if recovery {
        assert_eq!(super::super::test_seams::replay_timeout_ms(), 45000);
    }
    match mode {
        Retry => assert_eq!(response, REQUEST),
        Cancel => {
            assert!(
                response.contains(r#""id":1"#)
                    && response.contains(r#""code":-32800"#)
            );
            assert!(response.contains(FOLLOWUP));
        }
        CleanEof => assert!(response.is_empty()),
        Eof => wait_for(|| app.cancelled[0].load(SeqCst) > 0),
        Overflow => {}
    }
    let expected = match mode {
        Overflow => 33,
        Retry | Cancel => 2,
        _ => 1,
    };
    assert_eq!(app.requests.load(SeqCst), expected);
    drop(service);
}

#[test]
fn overflow() {
    run(Mode::Overflow);
}
#[test]
fn retry_unsent() {
    run(Mode::Retry);
}
#[test]
fn cancel_preserves_next() {
    run(Mode::Cancel);
}
#[test]
fn clean_eof_during_recovery() {
    run(Mode::CleanEof);
}
#[test]
fn cancel_eof_drain() {
    run(Mode::Eof);
}

#[test]
fn stdout_backpressure() {
    use std::process::{Command, Stdio};
    let target = std::env::var_os("MORI_BLOCKED_FRONTEND");
    // Only the parent owns a directory. The blocked child exits via _exit.
    let dir = target.is_none().then(TempDir::new);
    let root = target
        .as_deref()
        .map(std::path::Path::new)
        .unwrap_or_else(|| dir.as_ref().unwrap().0.as_path());
    let parent =
        std::ffi::CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the runtime parent is a live terminated string.
    let endpoint = Fixture(unsafe {
        crate::daemon_bootstrap::cbm_daemon_bootstrap_endpoint_new(
            parent.as_ptr(),
        )
    });
    assert!(!endpoint.0.is_null());
    let build = current_build();
    let mut id = identity(A);
    id.build_fingerprint = build.as_ptr();
    let mut bootstrap = config(&endpoint, &id);
    bootstrap.executable_path = c"unused".as_ptr();
    bootstrap.connect_timeout_ms = TIMEOUT;
    bootstrap.startup_timeout_ms = TIMEOUT;
    let cfg = SessionConfig {
        bootstrap,
        session_root: parent.as_ptr(),
        allowed_root: null(),
        tool_profile: 0,
        ui_update_mask: 0,
        ui_enabled: false,
        ui_port: 0,
    };
    if target.is_some() {
        let client = connect(&cfg);
        let (read, mut write) = std::io::pipe().unwrap();
        let writer = thread::spawn(move || {
            let mut message=br#"{"jsonrpc":"2.0","id":1,"method":"test/large","params":{"blob":""#.to_vec();
            let suffix = b"\"}}\n";
            message.resize(2 * 1024 * 1024 - suffix.len(), b'x');
            message.extend_from_slice(suffix);
            write.write_all(&message).unwrap();
        });
        // SAFETY: the test owns the input descriptor and a duplicate of
        // stdout. The frontend consumes the connected client.
        unsafe {
            let input = libc::fdopen(read.into_raw_fd(), c"r".as_ptr());
            let output = libc::fdopen(libc::dup(1), c"w".as_ptr());
            assert!(!input.is_null() && !output.is_null());
            assert!(
                cbm_daemon_frontend_mcp_run(
                    client,
                    &cfg,
                    input.cast(),
                    output.cast()
                ) < 0
            );
            writer.join().unwrap();
            assert_eq!(libc::fclose(input), 0);
            assert_eq!(libc::fclose(output), 0);
        }
        std::process::exit(47);
    }
    let app = App::default();
    app.release.store(true, SeqCst);
    let log = dir.as_ref().unwrap().path("conflicts.ndjson");
    let service = Service::start(&endpoint, &build, &log, &app, 30000);
    let sentinel = connect(&cfg);
    // Keep the reader open but never drain the child's output.
    let (_reader, writer) = std::io::pipe().unwrap();
    let mut blocked = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
        .env_clear()
        .env("HOME", root)
        .env("MORI_BLOCKED_FRONTEND", root)
        .stdout(Stdio::from(writer))
        .spawn()
        .unwrap();
    wait_within(4000, || app.answered.load(SeqCst));
    let deadline = Instant::now() + Duration::from_secs(90);
    let exit = loop {
        if let Some(status) = blocked.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            blocked.kill().unwrap();
            blocked.wait().unwrap();
            panic!("frontend did not exit after EOF");
        }
        thread::yield_now();
    };
    assert!(matches!(exit.code(), Some(1 | 47)), "{exit}");
    assert!(app.started.load(SeqCst));
    wait_within(4000, || app.cancelled[1].load(SeqCst) > 0);
    assert_eq!(app.total_cancelled.load(SeqCst), 1);
    assert_eq!(app.cancelled[0].load(SeqCst), 0);
    assert_eq!(app.cancelled[1].load(SeqCst), 1);
    // SAFETY: the sentinel has remained connected and is still owned here.
    assert!(unsafe { cbm_daemon_runtime_client_close(sentinel, TIMEOUT) });
    wait_within(4000, || app.cancelled[0].load(SeqCst) > 0);
    assert_eq!(app.cancelled[0].load(SeqCst), 1);
    assert_eq!(app.cancelled[1].load(SeqCst), 1);
    assert_eq!(app.total_cancelled.load(SeqCst), 2);
    drop(service);
}
