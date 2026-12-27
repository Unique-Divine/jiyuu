use super::super::{
    client::{CANCELLED, OK, REJECTED},
    wire,
};
use super::*;
use crate::daemon_test::TempDir;
use std::ffi::CString;
use std::ptr::null;
use std::sync::atomic::AtomicU64;

const TIMEOUT: u32 = 10000;

// The native cache resolver reads process state. Re-exec before creating
// the application so it can only open this test's databases.
fn isolated(run: impl FnOnce(&std::path::Path)) {
    run_isolated(None, run);
}
fn run_isolated(
    setting: Option<(&str, &str)>,
    run: impl FnOnce(&std::path::Path),
) {
    if let Some(cache) = std::env::var_os("MORI_APPLICATION_CHILD") {
        run(cache.as_ref());
        return;
    }
    let cache = TempDir::new();
    let home = TempDir::new();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.env_clear();
    if let Some((key, value)) = setting {
        child.env(key, value);
    }
    let result = child
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("MORI_APPLICATION_CHILD", &cache.0)
        .env("CBM_CACHE_DIR", &cache.0)
        .env("HOME", &home.0)
        .status()
        .unwrap();
    assert!(result.success());
}

struct Application {
    handle: *mut App,
    callbacks: Callbacks,
    token: AtomicU64,
}

impl Application {
    fn new() -> Self {
        // SAFETY: a null config selects the defaults.
        unsafe { Self::configured(null()) }
    }
    unsafe fn configured(config: *const AppConfig) -> Self {
        // SAFETY: the caller keeps all resources in the optional config
        // live until Application drops.
        let handle = unsafe { cbm_daemon_application_new(config) };
        assert!(!handle.is_null());
        // SAFETY: callbacks borrow this handle.
        let callbacks =
            unsafe { cbm_daemon_application_runtime_callbacks(handle) };
        Self {
            handle,
            callbacks,
            token: AtomicU64::new(1),
        }
    }
    fn open(&self, id: u64) -> Session<'_> {
        let cb = &self.callbacks;
        // SAFETY: the session borrows this application until close.
        let handle = unsafe { cb.session_open.unwrap()(cb.context, id, 1234) };
        assert!(!handle.is_null());
        Session { app: self, handle }
    }
    fn shutdown(&self) {
        // SAFETY: self keeps the application live.
        assert!(unsafe {
            cbm_daemon_application_shutdown(self.handle, TIMEOUT)
        });
    }
}

impl Drop for Application {
    fn drop(&mut self) {
        // SAFETY: all sessions have released the application.
        assert!(unsafe { cbm_daemon_application_free(self.handle) });
    }
}

struct Session<'a> {
    app: &'a Application,
    handle: *mut SessionHandle,
}
impl Drop for Session<'_> {
    fn drop(&mut self) {
        let cb = &self.app.callbacks;
        // SAFETY: the application outlives this session's only close.
        unsafe {
            cb.session_close.unwrap()(cb.context, self.handle);
        }
    }
}

impl Session<'_> {
    fn cancel_request(&self, token: u64) {
        let cb = &self.app.callbacks;
        // SAFETY: the session and its application remain live.
        unsafe {
            cb.request_cancel.unwrap()(cb.context, self.handle, token);
        }
    }
    fn tagged(&self, token: u64, input: &[u8]) -> (c_int, Option<Vec<u8>>) {
        let cb = &self.app.callbacks;
        let mut out = ptr::dangling_mut::<u8>();
        let mut len = u32::MAX;
        // SAFETY: both output slots are writable. The application returns
        // a malloc buffer or clears the pointer for an empty response.
        unsafe {
            let status = cb.request.unwrap()(
                cb.context,
                self.handle,
                token,
                input.as_ptr(),
                input.len() as u32,
                &mut out,
                &mut len,
            );
            assert_ne!(out, ptr::dangling_mut());
            if out.is_null() {
                assert_eq!(len, 0);
                return (status, None);
            }
            let bytes = std::slice::from_raw_parts(out, len as usize).to_vec();
            libc::free(out.cast());
            (status, Some(bytes))
        }
    }
    fn send(&self, input: &[u8], expected: c_int) -> Option<Vec<u8>> {
        let token = self.app.token.fetch_add(1, Ordering::Relaxed);
        let (status, response) = self.tagged(token, input);
        assert_eq!(status, expected);
        response
    }
    fn text(&self, kind: u8, message: &CStr) -> String {
        let bytes = self
            .send(&wire::encode_text(kind, message).unwrap(), OK)
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }
}

fn context(root: &CStr, allowed: Option<&CStr>) -> Vec<u8> {
    wire::encode_context(root, allowed, 0, None, None).unwrap()
}

#[test]
fn initial_store() {
    isolated(|_| {
        let app = Application::new();
        let session = app.open(300);
        // SAFETY: the session is open with no concurrent request.
        let mcp = unsafe { (*session.handle).mcp.as_ref() };
        assert!(crate::mcp_server::cbm_mcp_server_store(mcp).is_null());
        drop(session);
        app.shutdown();
    });
}

#[test]
fn scoped_token() {
    isolated(|_| {
        let dir = TempDir::new();
        let root = dir.path("");
        let app = Application::new();
        let session = app.open(301);
        let request = context(&root, Some(&root));
        session.cancel_request(7001);
        assert_eq!(session.tagged(7001, &request), (CANCELLED, None));
        session.cancel_request(7001);
        assert_eq!(session.tagged(7002, &request), (OK, None));
        drop(session);
        app.shutdown();
    });
}

#[test]
fn explicit_context() {
    isolated(|_| {
        let dir = TempDir::new();
        let root = dir.path("");
        let app = Application::new();
        let session = app.open(1);
        let ping = wire::encode_text(
            wire::MCP,
            cr#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        )
        .unwrap();
        session.send(&ping, REJECTED);
        let request = context(&root, Some(&root));
        session.send(&request, OK);
        session.send(&request, REJECTED);
        let reply = String::from_utf8(session.send(&ping, OK).unwrap()).unwrap();
        assert!(reply.contains(r#""result":{}"#));
        drop(session);
        app.shutdown();
    });
}

#[test]
fn utf8_context() {
    isolated(|_| {
        let dir = TempDir::new();
        std::fs::create_dir(dir.0.join("cbm-app-context-café")).unwrap();
        let root = dir.path("cbm-app-context-café");
        let app = Application::new();
        let session = app.open(311);
        assert_eq!(session.send(&context(&root, Some(&root)), OK), None);
        drop(session);
        app.shutdown();
    });
}

#[test]
fn notification() {
    isolated(|_| {
        let dir = TempDir::new();
        let app = Application::new();
        let session = app.open(2);
        session.send(&context(&dir.path(""), None), OK);
        let notification = wire::encode_text(
            wire::MCP,
            cr#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .unwrap();
        assert_eq!(session.send(&notification, OK), None);
    });
}

#[test]
fn copilot_hook() {
    isolated(|_| {
        let dir = TempDir::new();
        let root = dir.path("");
        let app = Application::new();
        let session = app.open(305);
        let request = wire::encode_context(
            &root,
            Some(&root),
            0,
            Some(c"SessionStart"),
            Some(c"copilot"),
        )
        .unwrap();
        session.send(&request, OK);
        let input =
            CString::new(format!(r#"{{"cwd":"{}"}}"#, root.to_str().unwrap()))
                .unwrap();
        let reply = session.text(wire::HOOK_AUGMENT, &input);
        assert!(
            reply.contains("additionalContext")
                && reply.contains("Session context")
        );
        assert!(!reply.contains("hookSpecificOutput"));
        drop(session);
        app.shutdown();
    });
}

fn config() -> AppConfig {
    // SAFETY: AppConfig consists of nullable pointers and integer limits.
    unsafe { std::mem::zeroed() }
}

fn settings() -> UiSettings {
    let mut settings = UiSettings::default();
    // SAFETY: the output is writable and matches cbm_ui_config_t.
    unsafe {
        cbm_ui_config_load(&mut settings);
    }
    settings
}

fn initial_ui() {
    let ui = UiSettings {
        enabled: false,
        port: 9749,
    };
    // SAFETY: ui remains live while the private config is saved.
    assert!(unsafe { cbm_ui_config_save(&ui) });
}

fn ui(
    session: &Session<'_>,
    mask: u8,
    enabled: u8,
    port: u32,
    len: usize,
    status: c_int,
) {
    let mut frame = [wire::SET_UI_CONFIG, mask, enabled, 0, 0, 0, 0];
    frame[3..].copy_from_slice(&port.to_be_bytes());
    assert_eq!(session.send(&frame[..len], status), None);
}

fn path_text(path: &std::path::Path) -> CString {
    CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
}

#[test]
fn masked_updates() {
    isolated(|cache| {
        initial_ui();
        let app = Application::new();
        let first = app.open(301);
        let second = app.open(302);
        let root = path_text(cache);
        let frame = context(&root, Some(&root));
        first.send(&frame, OK);
        second.send(&frame, OK);
        ui(&first, 1, 1, 0, 7, OK);
        ui(&second, 2, 0, 18432, 7, OK);
        let saved = settings();
        assert!(saved.enabled);
        assert_eq!(saved.port, 18432);
        drop((first, second));
        app.shutdown();
    });
}

#[test]
fn noncanonical_ui() {
    isolated(|cache| {
        initial_ui();
        let app = Application::new();
        let session = app.open(303);
        let root = path_text(cache);
        session.send(&context(&root, Some(&root)), OK);
        for (mask, enabled, port, len) in [
            (1, 1, 0, 6),
            (0, 0, 0, 7),
            (0x80, 0, 0, 7),
            (1, 2, 0, 7),
            (2, 0, 65536, 7),
            (1, 1, 9749, 7),
        ] {
            ui(&session, mask, enabled, port, len, REJECTED);
        }
        let saved = settings();
        assert!(!saved.enabled);
        assert_eq!(saved.port, 9749);
        drop(session);
        app.shutdown();
    });
}

#[test]
fn generation_proof() {
    isolated(|_| {
        let first_secret: [u8; 32] = std::array::from_fn(|i| i as u8);
        let second_secret = first_secret.map(|i| i + 1);
        let with_secret = |secret: &[u8]| AppConfig {
            readiness_secret: secret.as_ptr(),
            readiness_secret_length: secret.len(),
            ..config()
        };
        // SAFETY: the test owns both secrets through shutdown. The constructor
        // must reject the short length before copying the secret.
        let (first, second) = unsafe {
            assert!(
                cbm_daemon_application_new(&with_secret(&first_secret[..31]))
                    .is_null()
            );
            (
                Application::configured(&with_secret(&first_secret)),
                Application::configured(&with_secret(&second_secret)),
            )
        };
        let missing = Application::new();
        let a = first.open(304);
        let b = second.open(305);
        let c = missing.open(306);
        let mut challenge = vec![wire::UI_READINESS_PROOF];
        challenge.extend(32..64);
        let one = a.send(&challenge, OK).unwrap();
        let two = b.send(&challenge, OK).unwrap();
        assert_eq!(
            one,
            [
                0x62, 0x21, 0x5d, 0xe7, 0xbd, 0xdc, 0xea, 0x7e, 0x2c, 0x40,
                0x47, 0xff, 0x6b, 0xb9, 0x4f, 0x8d, 0x18, 0x26, 0x2f, 0xc8,
                0xb3, 0xf3, 0x64, 0x81, 0x34, 0xbb, 0x7d, 0x44, 0x15, 0x8f,
                0xf8, 0x4d,
            ]
        );
        assert_eq!(
            two,
            [
                0xe3, 0xb0, 0x69, 0x53, 0x9c, 0x19, 0xc2, 0x2d, 0x3f, 0x6d,
                0x34, 0x60, 0x67, 0x86, 0x15, 0x78, 0xbe, 0xa9, 0xc4, 0xb9,
                0xe4, 0x61, 0xcb, 0xf9, 0xb8, 0x06, 0xad, 0x1b, 0xcd, 0x64,
                0xa4, 0x81,
            ]
        );
        assert_ne!(one, two);
        a.send(&challenge[..32], REJECTED);
        c.send(&challenge, REJECTED);
        challenge.push(0);
        a.send(&challenge, REJECTED);
        drop((a, b, c));
        first.shutdown();
        second.shutdown();
        missing.shutdown();
    });
}

type Handle = *mut c_void;
type IndexFn =
    unsafe extern "C" fn(*const c_char, *const c_char, Handle) -> c_int;
unsafe extern "C" {
    fn cbm_store_open_memory() -> Handle;
    fn cbm_store_close(store: Handle);
    fn cbm_watcher_new(store: Handle, index: IndexFn, ctx: Handle) -> Handle;
    fn cbm_watcher_watch_count(watcher: Handle) -> c_int;
    fn cbm_watcher_stop(watcher: Handle);
    fn cbm_watcher_free(watcher: Handle);
    fn cbm_project_name_from_path(root: *const c_char) -> *mut c_char;
}

unsafe extern "C" fn noop(
    _project: *const c_char,
    _root: *const c_char,
    _ctx: Handle,
) -> c_int {
    0
}

struct Watch {
    store: Handle,
    watcher: Handle,
}
impl Watch {
    fn new(index: IndexFn) -> Self {
        // SAFETY: the watcher borrows the store until Watch drops.
        unsafe {
            let store = cbm_store_open_memory();
            assert!(!store.is_null());
            let watcher = cbm_watcher_new(store, index, ptr::null_mut());
            assert!(!watcher.is_null());
            Self { store, watcher }
        }
    }
    fn count(&self) -> c_int {
        // SAFETY: self owns the watcher.
        unsafe { cbm_watcher_watch_count(self.watcher) }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: applications using this watcher have been freed.
        unsafe {
            cbm_watcher_stop(self.watcher);
            cbm_watcher_free(self.watcher);
            cbm_store_close(self.store);
        }
    }
}

fn project(root: &CStr) -> String {
    // SAFETY: the input is terminated. The caller frees the copied name.
    unsafe {
        let name = cbm_project_name_from_path(root.as_ptr());
        assert!(!name.is_null());
        let text = CStr::from_ptr(name).to_str().unwrap().to_owned();
        libc::free(name.cast());
        text
    }
}

#[test]
fn restricted_profile() {
    isolated(|cache| {
        initial_ui();
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        std::fs::File::create(cache.join(format!("{}.db", project(&root))))
            .unwrap();
        let watch = Watch::new(noop);
        let cfg = AppConfig {
            watcher: watch.watcher.cast(),
            ..config()
        };
        // SAFETY: watch outlives app.
        let app = unsafe { Application::configured(&cfg) };
        let session = app.open(304);
        session.send(
            &wire::encode_context(&root, Some(&root), 2, None, None).unwrap(),
            OK,
        );
        let init = session.text(
            wire::MCP,
            cr#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        );
        assert!(
            init.contains("scout tool profile")
                && !init.contains("index_repository")
        );
        let index=session.text(wire::MCP,cr#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"index_repository","arguments":{}}}"#);
        assert!(index.contains("not available in the scout tool profile"));
        ui(&session, 1, 1, 0, 7, REJECTED);
        assert_eq!(watch.count(), 0);
        // SAFETY: app is still live.
        assert_eq!(unsafe { cbm_daemon_application_active_jobs(app.handle) }, 0);
        assert!(!settings().enabled);
        drop(session);
        app.shutdown();
    });
}

#[path = "watch_test.rs"]
mod watch_test;

#[test]
fn malformed_frames() {
    isolated(|_| {
        let dir = TempDir::new();
        let root = path_text(&dir.0);
        let app = Application::new();
        // SAFETY: app owns the handle for the entire test.
        unsafe {
            cbm_daemon_application_set_permanent(app.handle, true);
        }
        let session = app.open(7951);

        let before_context:&[&[u8]]=&[
b"\0",
b"\x07abc",
b"\xff",
b"\x02{}",
b"\x03\0\0\0\x01a{}",
b"\x04{}",
b"\x05\x01\x01\0\0\0\0",
b"\x060123456789abcdef0123456789abcdef",
b"\x01\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0",
b"\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
b"\x01\0\0\0\x02\0\0\0\0\0\0\0\0\0\0\0\0\0\0/",
b"\x01\0\0\0\x01\x02\0\0\0\0\0\0\0\0\0\0\0\0\0/",
b"\x01\0\0\0\x01\0\0\0\0\x01\0\0\0\0\0\0\0\0\0//",
b"\x01\0\0\0\x01\0\0\0\0\0\x03\0\0\0\0\0\0\0\0/",
b"\x01\0\0\0\x02\0\0\0\0\0\0\0\0\0\0\0\0\0\0/\0",
b"\x01\0\0\0\x01\0\0\0\0\0\x01\0\0\0\x01\0\0\0\0/x",
b"\x01\0\0\0\x01\x01\0\0\0\0\0\0\0\0\0\0\0\0\0/",
b"\x01\xff\xff\xff\xff\x01\xff\xff\xff\xff\0\xff\xff\xff\xff\xff\xff\xff\xff/",
];
        for frame in before_context {
            assert_eq!(session.send(frame, REJECTED), None, "{frame:?}");
        }
        session.send(&context(&root, Some(&root)), OK);
        let after_context: &[&[u8]] = &[
            b"\x02",
            b"\x02{\0}",
            b"\x03\0\0\0\x01",
            b"\x03\0\0\0\0a{}",
            b"\x03\0\0\0\x03a{}",
            b"\x03\xff\xff\xff\xffa{}",
            b"\x03\0\0\0\x01a{\0",
            b"\x04",
            b"\x04{\0}",
            b"\x05\x01\x01\0\0\0",
            b"\x07",
        ];
        for frame in after_context {
            assert_eq!(session.send(frame, REJECTED), None, "{frame:?}");
        }
        session.text(wire::MCP, cr#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
        drop(session);
        app.shutdown();
    });
}

#[path = "worker_test.rs"]
mod worker_test;
