use super::*;
use crate::daemon_test::TempDir;
use std::sync::{Barrier, Mutex};
use std::thread;

#[derive(Default)]
struct Startup {
    probes: usize,
    locks: usize,
    held: bool,
    handoffs: usize,
    spawns: usize,
    diagnostics: Vec<Vec<u8>>,
    available: bool,
    requires_unlock: bool,
    sequence: std::collections::VecDeque<c_int>,
    steady: Option<c_int>,
    muted: u64,
}

unsafe fn state<'a>(ctx: Native) -> std::sync::MutexGuard<'a, Startup> {
    // SAFETY: run supplies a shared mutex for the duration of each callback.
    unsafe { &*ctx.cast::<Mutex<Startup>>() }.lock().unwrap()
}

unsafe extern "C" fn probe(
    ctx: Native,
    _: *const c_void,
    _: *const BuildIdentity,
    _: u32,
    _: u32,
    client: *mut Native,
    out: *mut ConnectResult,
) -> c_int {
    // SAFETY: run keeps the callback context alive until bootstrap returns.
    let mut f = unsafe { state(ctx) };
    f.probes += 1;
    // SAFETY: bootstrap provides two writable result slots.
    let result = unsafe {
        *client = null_mut();
        out.write_bytes(0, 1);
        &mut *out
    };
    if let Some(status) = f.steady {
        if f.probes == 1 {
            result.muted_holder_pid = f.muted;
        }
        return status;
    }
    if let Some(status) = f.sequence.pop_front() {
        if status == PROBE_CONFLICT {
            result.status = CONNECT_CONFLICT;
            result.hello_status = 4;
            put(
                &mut result.message,
                b"CBM daemon could not start: conflicting versions",
            );
        }
        return status;
    }
    if !f.available {
        return PROBE_UNAVAILABLE;
    }
    if f.requires_unlock && f.held {
        return PROBE_RESERVED;
    }
    result.status = 1;
    result.hello_status = 1;
    result.client_id = 1;
    // SAFETY: the fake client is only checked for presence.
    unsafe { *client = std::ptr::dangling_mut() };
    PROBE_CONNECTED
}

unsafe extern "C" fn lock(
    ctx: Native,
    _: *const c_void,
    out: *mut Native,
) -> c_int {
    // SAFETY: run keeps the callback context alive until bootstrap returns.
    let mut f = unsafe { state(ctx) };
    f.locks += 1;
    if f.held {
        return 0;
    }
    f.held = true;
    // SAFETY: bootstrap supplies a writable handle.
    unsafe { *out = ctx };
    1
}

unsafe extern "C" fn handoff(ctx: Native, handle: Native) -> bool {
    // SAFETY: run keeps the callback context alive until bootstrap returns.
    let mut f = unsafe { state(ctx) };
    if handle != ctx || !f.held {
        return false;
    }
    f.handoffs += 1;
    true
}

unsafe extern "C" fn release(ctx: Native, handle: *mut Native) -> bool {
    // SAFETY: bootstrap passes the address of the acquired handle.
    unsafe {
        if *handle == ctx {
            // SAFETY: run keeps the callback context alive until bootstrap returns.
            state(ctx).held = false;
            *handle = null_mut();
        }
        (*handle).is_null()
    }
}

unsafe extern "C" fn spawn(ctx: Native, spec: *const LaunchSpec) -> bool {
    // SAFETY: run keeps the callback context alive until bootstrap returns.
    let mut f = unsafe { state(ctx) };
    // SAFETY: bootstrap lends a complete launch specification and argv.
    let spec = unsafe { &*spec };
    if spec.argc != 2
        || spec.argv[0].is_null()
        || spec.argv[1].is_null()
        || !spec.argv[2].is_null()
        || !spec.detached
        || spec.inherit_standard_handles
        || spec.use_shell
        || f.handoffs == 0
        || !f.held
    {
        return false;
    }
    // SAFETY: the second argument is a non-null C string.
    if unsafe { CStr::from_ptr(spec.argv[1]) } != c"--cbm-daemon-internal" {
        return false;
    }
    f.spawns += 1;
    if f.steady.is_some() {
        return false;
    }
    f.available = true;
    true
}

unsafe extern "C" fn show(ctx: Native, message: *const c_char) {
    // SAFETY: the callback borrows the terminated message.
    let message = unsafe { CStr::from_ptr(message) };
    // SAFETY: run keeps the callback context alive until bootstrap returns.
    unsafe { state(ctx) }
        .diagnostics
        .push(message.to_bytes().to_vec());
}

pub(crate) fn identity(build: &'static CStr) -> BuildIdentity {
    BuildIdentity {
        semantic_version: c"2.4.0".as_ptr(),
        build_fingerprint: build.as_ptr(),
        cache_fingerprint:
            c"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                .as_ptr(),
        protocol_abi: 3,
    }
}
pub(crate) const A: &CStr =
    c"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &CStr =
    c"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

unsafe extern "C" {
    fn cbm_daemon_ipc_endpoint_free(endpoint: *mut Endpoint);
    fn cbm_daemon_ipc_endpoint_address(endpoint: *const c_void)
    -> *const c_char;
    fn cbm_daemon_ipc_endpoint_runtime_dir(
        endpoint: *const c_void,
    ) -> *const c_char;
}

pub(crate) struct Fixture(pub(crate) Native);
impl Fixture {
    pub(crate) fn new(dir: &TempDir) -> Self {
        // SAFETY: the parent path is a live C string.
        let endpoint =
            unsafe { cbm_daemon_bootstrap_endpoint_new(dir.path("").as_ptr()) };
        assert!(!endpoint.is_null());
        Self(endpoint)
    }

    pub(crate) fn address(&self) -> &CStr {
        // SAFETY: the endpoint owns its address.
        unsafe { CStr::from_ptr(cbm_daemon_ipc_endpoint_address(self.0)) }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the fixture owns this endpoint.
        unsafe { cbm_daemon_ipc_endpoint_free(self.0.cast()) };
    }
}

pub(crate) fn config(endpoint: &Fixture, id: &BuildIdentity) -> BootstrapConfig {
    BootstrapConfig {
        role: ProcessRole::McpClient as c_int,
        endpoint: endpoint.0,
        identity: id,
        executable_path: c"/tmp/cbm".as_ptr(),
        connect_timeout_ms: 1,
        startup_timeout_ms: 2000,
        spawn_permanent: false,
    }
}

fn run(
    fake: &Mutex<Startup>,
    config: &BootstrapConfig,
    expected: c_int,
) -> BootstrapResult {
    let ops = Ops {
        context: std::ptr::from_ref(fake).cast_mut().cast(),
        probe: Some(probe),
        startup_lock_try_acquire: Some(lock),
        startup_lock_prepare_handoff: Some(handoff),
        startup_lock_release: Some(release),
        spawn_daemon: Some(spawn),
        visible_diagnostic: Some(show),
        start_failure_probe: None,
    };
    // SAFETY: all-zero is a valid initial result. The fake and config stay
    // live while bootstrap calls the callbacks synchronously.
    unsafe {
        let mut result = zeroed();
        assert_eq!(
            cbm_daemon_bootstrap_execute_with_ops(config, &ops, &mut result),
            expected
        );
        assert_eq!(result.status, expected);
        result
    }
}

#[test]
fn bypass_stateless() {
    let fake = Mutex::new(Startup::default());
    // SAFETY: the config contains only integers, pointers and a bool.
    let mut cfg: BootstrapConfig = unsafe { zeroed() };
    cfg.role = ProcessRole::Stateless as c_int;
    run(&fake, &cfg, BYPASSED);
    let f = fake.into_inner().unwrap();
    assert_eq!((f.probes, f.spawns, f.diagnostics.len()), (0, 0, 0));
}

#[test]
fn existing_daemon() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let id = identity(A);
    let mut cfg = config(&endpoint, &id);
    cfg.connect_timeout_ms = 50;
    let fake = Mutex::new(Startup {
        available: true,
        ..Startup::default()
    });
    let result = run(&fake, &cfg, CONNECTED);
    assert!(!result.client.is_null());
    assert!(!result.daemon_spawned);
    assert_eq!(fake.into_inner().unwrap().spawns, 0);
}

#[test]
fn visible_conflict() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let id = identity(B);
    let mut cfg = config(&endpoint, &id);
    cfg.connect_timeout_ms = 50;
    let fake = Mutex::new(Startup {
        sequence: [PROBE_CONFLICT].into(),
        ..Startup::default()
    });
    assert!(run(&fake, &cfg, CONFLICT).client.is_null());
    let f = fake.into_inner().unwrap();
    assert_eq!(f.spawns, 0);
    assert_eq!(f.diagnostics.len(), 1);
    assert!(
        String::from_utf8_lossy(&f.diagnostics[0])
            .contains("conflicting versions")
    );
}

#[test]
fn terminal_never_exits() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let id = identity(A);
    let mut cfg = config(&endpoint, &id);
    cfg.role = ProcessRole::HookClient as c_int;
    cfg.startup_timeout_ms = 20;
    let fake = Mutex::new(Startup {
        steady: Some(PROBE_TERMINAL),
        ..Startup::default()
    });
    run(&fake, &cfg, FAILED);
    let f = fake.into_inner().unwrap();
    assert!(!f.held);
    assert_eq!(f.spawns, 0);
}

fn replacement(startup: Startup) {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let fake = Mutex::new(startup);
    let result = run(&fake, &config(&endpoint, &identity(A)), CONNECTED);
    assert!(!result.client.is_null());
    assert!(result.daemon_spawned);
    let f = fake.into_inner().unwrap();
    assert_eq!(f.spawns, 1);
    assert!(!f.held);
}

#[test]
fn terminal_then_absent() {
    replacement(Startup {
        sequence: [PROBE_TERMINAL].into(),
        ..Startup::default()
    });
}

#[test]
fn reserved_then_absent() {
    replacement(Startup {
        sequence: [PROBE_RESERVED].into(),
        ..Startup::default()
    });
}

#[test]
fn release_handoff() {
    replacement(Startup {
        requires_unlock: true,
        ..Startup::default()
    });
}

#[test]
fn reserved_then_connectable() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let fake = Mutex::new(Startup {
        sequence: [PROBE_RESERVED; 2].into(),
        available: true,
        ..Startup::default()
    });
    let result = run(&fake, &config(&endpoint, &identity(A)), CONNECTED);
    assert!(!result.daemon_spawned);
    let f = fake.into_inner().unwrap();
    assert_eq!((f.locks, f.spawns), (0, 0));
    assert!(f.probes >= 3);
}

#[test]
fn concurrent_first_clients() {
    let dir = TempDir::new();
    let fake = Mutex::new(Startup::default());
    let barrier = Barrier::new(2);
    let connect = || {
        barrier.wait();
        let endpoint = Fixture::new(&dir);
        let id = identity(A);
        let mut cfg = config(&endpoint, &id);
        cfg.connect_timeout_ms = 10;
        run(&fake, &cfg, CONNECTED).daemon_spawned
    };
    thread::scope(|scope| {
        let other = scope.spawn(connect);
        assert_ne!(connect(), other.join().unwrap());
    });
    assert_eq!(fake.into_inner().unwrap().spawns, 1);
}

#[test]
fn rejected_connection() {
    // SAFETY: every field is an integer or byte array.
    let mut c: ConnectResult = unsafe { zeroed() };
    c.status = CONNECT_REJECTED;
    put(&mut c.message, b"CBM daemon connection capacity reached");
    for lifetime in [1, 0, -1] {
        assert_eq!(classify_failed_connect(&c, lifetime), PROBE_RESERVED);
    }
    put(&mut c.message, b"CBM daemon is stopping");
    assert_eq!(classify_failed_connect(&c, 1), PROBE_TERMINAL);
    // SAFETY: every field is an integer or byte array.
    let absent = unsafe { zeroed() };
    for (lifetime, expected) in [
        (1, PROBE_RESERVED),
        (0, PROBE_UNAVAILABLE),
        (-1, PROBE_ERROR),
    ] {
        assert_eq!(classify_failed_connect(&absent, lifetime), expected);
    }
}

#[test]
fn muted_holder() {
    // SAFETY: every field is an integer or byte array.
    let mut c: ConnectResult = unsafe { zeroed() };
    c.muted_holder_pid = 4242;
    for lifetime in [1, 0, -1] {
        assert_eq!(classify_failed_connect(&c, lifetime), PROBE_RESERVED);
    }
    c.status = CONNECT_REJECTED;
    put(&mut c.message, b"CBM daemon is stopping");
    assert_eq!(classify_failed_connect(&c, 0), PROBE_TERMINAL);
}

#[test]
fn stable_endpoint() {
    let dir = TempDir::new();
    let first = Fixture::new(&dir);
    assert_eq!(first.address(), Fixture::new(&dir).address());
}

fn check_launch(permanent: bool) {
    let path = c"/tmp/cbm exact";
    // SAFETY: the static path outlives the launch spec and its argv.
    unsafe {
        let spec = launch_spec(path.as_ptr(), permanent).unwrap();
        assert_eq!(spec.argc, if permanent { 3 } else { 2 });
        assert_eq!(CStr::from_ptr(spec.executable_path), path);
        assert_eq!(CStr::from_ptr(spec.argv[0]), path);
        assert_eq!(CStr::from_ptr(spec.argv[1]), c"--cbm-daemon-internal");
        if permanent {
            assert_eq!(CStr::from_ptr(spec.argv[2]), c"--cbm-daemon-permanent");
        }
        assert!(spec.argv[spec.argc].is_null());
        assert!(
            spec.detached && !spec.use_shell && !spec.inherit_standard_handles
        );
    }
}

#[test]
fn detached_role() {
    check_launch(false);
}
#[test]
fn permanent_spec() {
    check_launch(true);
}

#[test]
fn failed_waits() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let id = identity(A);
    let mut cfg = config(&endpoint, &id);
    cfg.startup_timeout_ms = 20;
    cfg.executable_path = c"/bin/sh".as_ptr();
    let failed = "CBM daemon could not start within 20 ms";
    let active = "CBM daemon is active or starting but could not accept this client within 20 ms";
    for (probe, muted, status, spawns, message) in [
        (PROBE_UNAVAILABLE, 0, FAILED, 1, failed),
        (PROBE_ERROR, 0, FAILED, 0, failed),
        (PROBE_RESERVED, 0, FAILED, 0, active),
        (PROBE_TERMINAL, 0, FAILED, 0, active),
        (
            PROBE_RESERVED,
            4242,
            FAILED,
            0,
            "CBM daemon endpoint is held by pid 4242 but that process answered no rendezvous within 20 ms; the daemon runtime is likely dead — stop that process, then retry",
        ),
        (
            PROBE_CONFLICT,
            0,
            CONFLICT,
            0,
            "the running daemon cannot serve this client. Run `mori daemon stop`, then retry",
        ),
    ] {
        let fake = Mutex::new(Startup {
            steady: Some(probe),
            muted,
            ..Startup::default()
        });
        let result = run(&fake, &cfg, status);
        assert!(result.client.is_null() && !result.daemon_spawned);
        assert_eq!(text(&result.message), message.as_bytes());
        let f = fake.into_inner().unwrap();
        assert_eq!(f.diagnostics, [message.as_bytes()]);
        assert_eq!(f.spawns, spawns);
        assert!(!f.held);
    }
}

pub(super) fn child(case: &str, dir: &TempDir) -> std::process::Command {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", thread::current().name().unwrap(), "--nocapture"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &dir.0)
        .env("CBM_CACHE_DIR", dir.0.join("cache"))
        .env("CBM_RUNTIME_DIR", &dir.0)
        .env("MORI_BOOTSTRAP_CASE", case);
    cmd
}

#[test]
fn relocated_runtime() {
    let dir = TempDir::new();
    match std::env::var("MORI_BOOTSTRAP_CASE").as_deref() {
        Ok("valid") => {
            // SAFETY: null requests the environment-selected parent.
            let relocated =
                Fixture(unsafe { cbm_daemon_bootstrap_endpoint_new(null()) });
            assert!(!relocated.0.is_null());
            let explicit = Fixture::new(&dir);
            let runtime = |endpoint: &Fixture| {
                // SAFETY: the non-null endpoint owns its runtime path.
                let path = unsafe {
                    CStr::from_ptr(cbm_daemon_ipc_endpoint_runtime_dir(
                        endpoint.0,
                    ))
                };
                std::path::PathBuf::from(path.to_str().unwrap())
            };
            let parent = std::fs::canonicalize(
                std::env::var_os("CBM_RUNTIME_DIR").unwrap(),
            )
            .unwrap();
            assert!(runtime(&relocated).starts_with(&parent));
            assert!(
                runtime(&explicit).starts_with(dir.0.canonicalize().unwrap())
            );
            assert!(!runtime(&explicit).starts_with(parent));
        }
        Ok("invalid") => {
            // SAFETY: null requests the unusable parent set by the parent test.
            assert!(
                unsafe { cbm_daemon_bootstrap_endpoint_new(null()) }.is_null()
            );
        }
        _ => {
            assert!(child("valid", &dir).status().unwrap().success());
            assert!(
                child("invalid", &dir)
                    .env("CBM_RUNTIME_DIR", dir.0.join("absent/nested"))
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn synchronous_launch_failure() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let id = identity(A);
    let mut cfg = config(&endpoint, &id);
    let missing = dir.path("definitely-missing-cbm");
    cfg.executable_path = missing.as_ptr();
    let start = now_ms();
    // SAFETY: all config fields stay live and the result accepts all-zero initialization.
    unsafe {
        let mut result = zeroed();
        assert_eq!(cbm_daemon_bootstrap_execute(&cfg, &mut result), FAILED);
        assert!(!result.daemon_spawned);
    }
    assert!(now_ms() - start < 1000);
}

#[cfg(target_os = "linux")]
#[test]
fn detached_daemon() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Instant};
    let dir = TempDir::new();
    if std::env::var("MORI_BOOTSTRAP_CASE").as_deref() != Ok("detach") {
        assert!(child("detach", &dir).status().unwrap().success());
        return;
    }
    let endpoint = Fixture::new(&dir);
    let id = identity(A);
    let mut cfg = config(&endpoint, &id);
    let script = dir.0.join("daemon");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import os
import sys
with open('/proc/self/status') as f:
    rows = [line.split() for line in f]
status = {row[0]: row[1] for row in rows if len(row) > 1}
fds = [os.readlink(f'/proc/self/fd/{fd}') for fd in range(3)]
leaked = 'yes' if os.path.lexists('/proc/self/fd/200') else 'no'
mask, blocked = status['Umask:'], status['SigBlk:']
sid = os.getsid(0)
leader = 'yes' if sid == os.getpid() else 'no'
path = sys.argv[0]
with open(path + '.tmp', 'w') as f:
    print(len(sys.argv) - 1, sys.argv[1], *fds, mask, f'leaked={leaked}',
          f'blocked={blocked}', f'leader={leader}', f'sid={sid}', file=f)
os.replace(path + '.tmp', path + '.out')
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path("daemon");
    cfg.executable_path = path.as_ptr();
    cfg.startup_timeout_ms = 200;
    // SAFETY: this isolated test process owns descriptor 200. The signal
    // mask and umask are restored before checking the child report.
    let (result, sid) = unsafe {
        assert_eq!(libc::dup2(libc::STDERR_FILENO, 200), 200);
        let mut block = zeroed();
        let mut previous = zeroed();
        libc::sigemptyset(&mut block);
        libc::sigaddset(&mut block, libc::SIGUSR1);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &block, &mut previous),
            0
        );
        let old = libc::umask(0o022);
        let mut result = zeroed();
        let status = cbm_daemon_bootstrap_execute(&cfg, &mut result);
        libc::umask(old);
        libc::pthread_sigmask(libc::SIG_SETMASK, &previous, null_mut());
        libc::close(200);
        assert_eq!(status, FAILED);
        (result, libc::getsid(0))
    };
    assert!(result.daemon_spawned);
    assert_eq!(
        text(&result.message),
        b"CBM daemon could not start within 200 ms"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let report = dir.0.join("daemon.out");
    while !report.exists() {
        assert!(Instant::now() < deadline, "missing daemon report");
        thread::yield_now();
    }
    let state = fs::read_to_string(report).unwrap();
    let (prefix, child_sid) = state.trim_end().split_once(" sid=").unwrap();
    assert_ne!(child_sid.parse::<i32>().unwrap(), sid);
    assert_eq!(
        prefix,
        "1 --cbm-daemon-internal /dev/null /dev/null /dev/null 0077 leaked=no blocked=0000000000000000 leader=no"
    );
}

pub(crate) fn current_build() -> [c_char; 65] {
    unsafe extern "C" {
        fn cbm_daemon_runtime_process_build_fingerprint(
            pid: u64,
            out: *mut c_char,
        ) -> bool;
    }
    let mut out = [0; 65];
    // SAFETY: the output has room for the complete fingerprint and NUL.
    assert!(unsafe {
        cbm_daemon_runtime_process_build_fingerprint(
            u64::from(std::process::id()),
            out.as_mut_ptr(),
        )
    });
    out
}

static SPAWNS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

// Re-exec the test binary to run a real host in a separate process. When
// it exits the failure record is complete and its lifetime lock is gone.
unsafe extern "C" fn spawn_host(_: Native, spec: *const LaunchSpec) -> bool {
    // SAFETY: bootstrap lends the launch spec through this callback.
    if !unsafe { &*spec }.detached
        || SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) != 0
    {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let thread = thread::current();
    let Some(name) = thread.name() else {
        return false;
    };
    std::process::Command::new(exe)
        .args(["--exact", name, "--nocapture"])
        .env("MORI_BOOTSTRAP_CASE", "host")
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn publication_failure() {
    let Ok(case) = std::env::var("MORI_BOOTSTRAP_CASE") else {
        let dir = TempDir::new();
        std::os::unix::fs::DirBuilderExt::mode(
            &mut std::fs::DirBuilder::new(),
            0o700,
        )
        .create(dir.0.join("cache"))
        .unwrap();
        assert!(child("client", &dir).status().unwrap().success());
        return;
    };
    // SAFETY: this process has a private CBM_RUNTIME_DIR.
    let endpoint = Fixture(unsafe { cbm_daemon_bootstrap_endpoint_new(null()) });
    assert!(!endpoint.0.is_null());
    let build = current_build();
    let mut id = identity(A);
    id.build_fingerprint = build.as_ptr();
    let executable = c"/enospc-host-test";
    if case == "host" {
        crate::ipc::set_write_failure(libc::ENOSPC);
        // SAFETY: the endpoint and identity remain valid until the host exits.
        assert_eq!(
            unsafe {
                crate::daemon_host::run_for_test(endpoint.0, id, executable)
            },
            -1
        );
        return;
    }
    let mut cfg = config(&endpoint, &id);
    cfg.executable_path = executable.as_ptr();
    cfg.connect_timeout_ms = 200;
    cfg.startup_timeout_ms = 30000;
    let context = production::Context::default();
    let mut ops = production::ops(&context);
    ops.spawn_daemon = Some(spawn_host);
    // SAFETY: config and ops live through the synchronous call, and a
    // zeroed result is valid.
    let result = unsafe {
        let mut result = zeroed();
        assert_eq!(
            cbm_daemon_bootstrap_execute_with_ops(&cfg, &ops, &mut result),
            FAILED
        );
        result
    };
    assert!(result.daemon_spawned);
    assert_eq!(SPAWNS.load(std::sync::atomic::Ordering::Relaxed), 1);
    let path = format!("{}.pending.tmp", endpoint.address().to_str().unwrap());
    let log = std::fs::read_to_string(
        std::path::PathBuf::from(std::env::var_os("CBM_CACHE_DIR").unwrap())
            .join("logs/cbm-daemon.log"),
    )
    .unwrap();
    let (_, error) = log.split_once("msg=daemon.ipc.listen_failed").unwrap();
    assert!(error.contains("errno=ENOSPC") && error.contains(&path));
    let message = String::from_utf8_lossy(text(&result.message));
    assert!(
        message.contains("failed to start")
            && message.contains("ENOSPC")
            && message.contains(&path),
        "{message}"
    );
    assert!(!message.contains("active or starting"));
}

impl Fixture {
    pub(crate) fn keyed(key: &CStr) -> Self {
        let parent = std::env::var_os("CBM_RUNTIME_DIR").unwrap();
        let parent = std::ffi::CString::new(parent.as_encoded_bytes()).unwrap();
        // SAFETY: both arguments are live C strings. Fixture owns the new endpoint.
        let ep = unsafe {
            cbm_daemon_ipc_endpoint_new(key.as_ptr(), parent.as_ptr())
        };
        assert!(!ep.is_null());
        Self(ep.cast())
    }
}
