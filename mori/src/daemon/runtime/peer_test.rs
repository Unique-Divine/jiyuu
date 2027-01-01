use super::*;
use crate::daemon_runtime::native::{Listener, cbm_daemon_ipc_listener_close};

#[test]
fn mute_holder() {
    let dir = TempDir::new();
    let ep = Fixture::new(&dir);
    let build = current_build();
    let mut id = identity(c"2.4.0", A);
    id.build_fingerprint = build.as_ptr();
    // SAFETY: ep owns the endpoint while the accept thread opens the listener.
    let listener = unsafe { crate::ipc::test_listener(ep.0) } as usize;
    let holder = std::thread::spawn(move || {
        let listener = listener as *mut Listener;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut held = Vec::new();
        while held.len() < 2 && std::time::Instant::now() < deadline {
            // SAFETY: the holder exclusively owns the listener through close.
            if let Some(connection) =
                unsafe { Connection::accept(listener, 50) }.unwrap()
            {
                held.push(connection);
            }
        }
        // Keep both streams mute until the caller has timed out.
        (held, listener as usize)
    });
    let (client, result) = attempt_with_timeout(&ep, &id, 500);
    // SAFETY: the borrowed endpoint and identity stay valid, and the status
    // record contains only integers, booleans and arrays.
    let (active, status) = unsafe {
        let mut status = std::mem::zeroed();
        let active = cbm_daemon_runtime_request_status(
            ep.0.cast(),
            &id,
            500,
            &mut status,
        );
        (active, status)
    };
    let (held, listener) = holder.join().unwrap();
    for conn in held {
        conn.close();
    }
    // SAFETY: the thread returned sole ownership to us.
    unsafe {
        cbm_daemon_ipc_listener_close(listener as *mut Listener);
    }
    let pid = u64::from(std::process::id());
    assert!(client.is_none());
    assert_eq!(result.status, 0);
    assert_eq!(result.muted_endpoint_holder_pid, pid);
    assert!(!active);
    assert_eq!(status.muted_endpoint_holder_pid, pid);
}

/// A client that waits long for the answer still sees at once that the daemon
/// closed the connection, as the system does when a daemon dies.
#[test]
fn lost_holder() {
    let dir = TempDir::new();
    let ep = Fixture::new(&dir);
    let build = current_build();
    let mut id = identity(c"2.4.0", A);
    id.build_fingerprint = build.as_ptr();
    // SAFETY: ep owns the endpoint while the accept thread opens the listener.
    let listener = unsafe { crate::ipc::test_listener(ep.0) } as usize;
    let holder = std::thread::spawn(move || {
        // SAFETY: the holder is the only user of the listener.
        let accepted =
            unsafe { Connection::accept(listener as *mut Listener, TIMEOUT) };
        accepted.unwrap().unwrap().close();
    });
    let start = std::time::Instant::now();
    // SAFETY: the endpoint and identity live for the call, and zero is a valid
    // result.
    let client = unsafe {
        let mut result = std::mem::zeroed();
        cbm_daemon_runtime_client_connect_patient(
            ep.0.cast(),
            &id,
            TIMEOUT,
            600_000,
            &mut result,
        )
    };
    let waited = start.elapsed();
    holder.join().unwrap();
    // SAFETY: the holder thread is done with the listener.
    unsafe { cbm_daemon_ipc_listener_close(listener as *mut Listener) };
    assert!(client.is_null());
    assert!(waited < std::time::Duration::from_secs(60), "{waited:?}");
}

use super::application_test::within;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

type Ptr = *mut c_void;

// The host names its own ABI mirrors for the application config and callbacks.
// Here the config is null and the runtime consumes the callback table directly.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_project_name_from_path(path: *const c_char) -> *mut c_char;
    fn cbm_store_open_path(path: *const c_char) -> Ptr;
    fn cbm_store_upsert_project(
        store: Ptr,
        name: *const c_char,
        root: *const c_char,
    ) -> c_int;
    fn cbm_store_close(store: Ptr);
    fn cbm_daemon_application_new(config: *const c_void) -> Ptr;
    fn cbm_daemon_application_runtime_callbacks(app: Ptr) -> RawCallbacks;
    fn cbm_daemon_application_shutdown(app: Ptr, timeout: u32) -> bool;
    fn cbm_daemon_application_free(app: Ptr) -> bool;
    fn cbm_daemon_application_client_set_context(
        client: Ptr,
        root: *const c_char,
        allowed: *const c_char,
        profile: c_int,
        event: *const c_char,
        dialect: *const c_char,
        timeout: u32,
    ) -> c_int;
    fn cbm_daemon_application_client_tool(
        client: Ptr,
        tool: *const c_char,
        args: *const c_char,
        out: *mut *mut u8,
        len: *mut u32,
        timeout: u32,
    ) -> c_int;
}

fn seed(root: &CStr, cache: &Path) -> String {
    // SAFETY: the store copies the project name and root before close.
    unsafe {
        let name = cbm_project_name_from_path(root.as_ptr());
        assert!(!name.is_null());
        let project = CStr::from_ptr(name).to_str().unwrap().to_owned();
        libc::free(name.cast());
        let db = cache.join(format!("{project}.db"));
        let path = CString::new(db.as_os_str().as_encoded_bytes()).unwrap();
        let store = cbm_store_open_path(path.as_ptr());
        assert!(!store.is_null());
        let name = CString::new(project.as_str()).unwrap();
        let result =
            cbm_store_upsert_project(store, name.as_ptr(), root.as_ptr());
        cbm_store_close(store);
        assert_eq!(result, 0);
        project
    }
}

fn tool(
    peer: &Peer,
    name: &CStr,
    arguments: &str,
    timeout: u32,
) -> (c_int, Vec<u8>) {
    let args = CString::new(arguments).unwrap();
    let mut out = null_mut();
    let mut len = 0;
    // SAFETY: the peer, arguments and outputs live through this call.
    // The caller owns the returned allocation.
    unsafe {
        let status = cbm_daemon_application_client_tool(
            peer.0.cast(),
            name.as_ptr(),
            args.as_ptr(),
            &mut out,
            &mut len,
            timeout,
        );
        let bytes = if out.is_null() {
            assert_eq!(len, 0);
            vec![]
        } else {
            assert_ne!(status, 0);
            slice::from_raw_parts(out, len as usize).to_vec()
        };
        libc::free(out.cast());
        (status, bytes)
    }
}

#[cfg(target_os = "linux")]
fn image(pid: i32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
fn image(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = [0u8; 4096];
    // SAFETY: the kernel receives the size of the writable path buffer.
    let size = unsafe {
        libc::proc_pidpath(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32)
    };
    (size > 0).then(|| {
        PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..size as usize]))
    })
}

fn block_git(marker: &Path) {
    use std::io::Write;
    let mut file = match fs::File::create_new(marker) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return,
        Err(err) => panic!("{err}"),
    };
    // SAFETY: only the isolated git helper changes its own dispositions.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::alarm(90);
    }
    writeln!(file, "{}", std::process::id()).unwrap();
    drop(file);
    loop {
        std::thread::park();
    }
}

struct Application(Ptr);
impl Drop for Application {
    fn drop(&mut self) {
        // SAFETY: all runtime callbacks have returned and we own this handle.
        unsafe {
            let stopped = cbm_daemon_application_shutdown(self.0, TIMEOUT);
            assert!(cbm_daemon_application_free(self.0));
            assert!(stopped);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn child_disconnect() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let exe = std::env::current_exe().unwrap();
    if exe.ends_with("git-helper") {
        block_git(&exe.parent().unwrap().join("git.pid"));
        return;
    }
    let Some(work) = std::env::var_os("MORI_CHILD_WORK") else {
        let dir = TempDir::new();
        for name in ["root", "bin", "cache"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dir.0.join(name))
                .unwrap();
        }
        let bin = dir.0.join("bin");
        fs::copy(&exe, bin.join("git-helper")).unwrap();
        let entry = bin.join("git");
        // Replace git's arguments with the libtest filter. exec preserves the PID.
        let wrapper = format!(
            "#!/bin/sh\nexec \"$0-helper\" --exact '{}' --nocapture\n",
            std::thread::current().name().unwrap()
        );
        fs::write(&entry, wrapper).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(bin).chain(std::env::split_paths(&path));
        let status = subprocess(&exe)
            .env("MORI_CHILD_WORK", &dir.0)
            .env("HOME", &dir.0)
            .env("CBM_CACHE_DIR", dir.0.join("cache"))
            .env("PATH", std::env::join_paths(paths).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    let work = PathBuf::from(work);
    let root =
        CString::new(work.join("root").as_os_str().as_encoded_bytes()).unwrap();
    let project = seed(&root, &work.join("cache"));
    // SAFETY: a null config selects application defaults. The app outlives rt.
    let app = Application(unsafe { cbm_daemon_application_new(null()) });
    assert!(!app.0.is_null());
    // SAFETY: callbacks borrow the live application through runtime shutdown.
    let rt = unsafe {
        Runtime::with_callbacks(
            5000,
            false,
            8,
            false,
            cbm_daemon_application_runtime_callbacks(app.0),
        )
    };
    let (first, _) = rt.connect();
    let (second, _) = rt.connect();
    for client in [&first, &second] {
        // SAFETY: root and client stay live, optional fields are null.
        let status = unsafe {
            cbm_daemon_application_client_set_context(
                client.0.cast(),
                root.as_ptr(),
                root.as_ptr(),
                0,
                null(),
                null(),
                TIMEOUT,
            )
        };
        assert_eq!(status, 1);
    }
    let probe = || {
        let args = format!(
            r#"{{"project":"{project}","traces":[{{"caller":"runtime-probe-a","callee":"runtime-probe-b"}}]}}"#
        );
        let (status, bytes) = tool(&second, c"ingest_traces", &args, TIMEOUT);
        assert_eq!(status, 1);
        assert!(String::from_utf8_lossy(&bytes).contains("pairs_unmatched"));
    };
    probe();
    let marker = work.join("bin/git.pid");
    let expected = work.join("bin/git-helper").canonicalize().unwrap();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            tool(
                &first,
                c"detect_changes",
                &format!(r#"{{"project":"{project}"}}"#),
                15000,
            )
        });
        let pid = || {
            fs::read_to_string(&marker)
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|&pid| pid > 1)
        };
        assert!(within(5000, || pid().is_some()));
        let child = pid().unwrap();
        let matches = || image(child).as_ref() == Some(&expected);
        assert!(matches());
        assert!(first.begin());
        rt.wait_clients(1);
        assert!(within(3000, || !matches()));
        assert!(within(5000, || task.is_finished()));
        assert_eq!(task.join().unwrap(), (0, vec![]));
    });
    assert!(!first.finish());
    probe();
    assert!(second.close());
    rt.exited();
}
