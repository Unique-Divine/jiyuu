use super::*;
use std::process::Command;
use std::time::{Duration, Instant};

const CHILD: &str = "MORI_TEST_OLD_DAEMON";

/// Reads back and closes a temporary file.
unsafe fn written(file: *mut libc::FILE) -> String {
    let mut bytes = vec![0; 4096];
    // SAFETY: the caller passes an open stream and gives it up.
    unsafe {
        libc::rewind(file);
        let count = libc::fread(bytes.as_mut_ptr().cast(), 1, bytes.len(), file);
        libc::fclose(file);
        bytes.truncate(count);
    }
    String::from_utf8(bytes).unwrap()
}

/// Run by the test below in a process of its own, because a daemon owns
/// process-wide state. The daemon is older and speaks another protocol.
fn newer_client_meets_an_older_permanent_daemon() {
    static STOP: AtomicI32 = AtomicI32::new(0);
    let executable = c"/proc/self/exe";
    // SAFETY: the native calls borrow live local records, and the daemon
    // thread ends before its endpoint and identity do.
    unsafe {
        let mut client: BuildIdentity = std::mem::zeroed();
        assert_eq!(cbm_entry_build_identity(&mut client), 0);
        client.semantic_version = c"0.14.8".as_ptr();
        let mut daemon = client;
        daemon.semantic_version = c"0.14.6".as_ptr();
        daemon.protocol_abi = client.protocol_abi + 1;

        let endpoint = cbm_entry_daemon_endpoint_new();
        assert!(!endpoint.is_null());
        let host = HostConfig {
            endpoint,
            identity: daemon,
            executable_path: executable.as_ptr(),
            stop_requested: ptr::addr_of!(STOP).cast_mut(),
            permanent: true,
        };
        let host = ptr::addr_of!(host) as usize;
        std::thread::scope(|scope| {
            let running =
                scope.spawn(move || cbm_daemon_host_run(host as *const _));
            let mut connect: ConnectResult = std::mem::zeroed();
            let mut daemon_accepts = || {
                let session = cbm_daemon_runtime_client_connect(
                    endpoint,
                    ptr::from_ref(&daemon).cast(),
                    1000,
                    &mut connect,
                );
                !session.is_null()
                    && cbm_daemon_runtime_client_close(session, 5000)
            };
            let deadline = Instant::now() + Duration::from_secs(30);
            while !daemon_accepts() {
                assert!(!running.is_finished() && Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }

            let config = BootstrapConfig {
                role: ProcessRole::McpClient,
                endpoint,
                identity: ptr::from_ref(&client).cast(),
                executable_path: executable.as_ptr(),
                connect_timeout_ms: 1000,
                startup_timeout_ms: 1000,
                spawn_permanent: false,
            };
            let mut result: BootstrapResult = std::mem::zeroed();
            let status = client_bootstrap(&config, &mut result);
            let (out, err) = (libc::tmpfile(), libc::tmpfile());
            assert!(!out.is_null() && !err.is_null());
            let hook = Frontend {
                endpoint: cbm_entry_daemon_endpoint_new(),
                identity: client,
                input: ptr::null_mut(),
                out: Stream(out),
                err: Stream(err),
            }
            .hook(ptr::null(), ptr::null());
            let notice = [written(out), written(err)];
            let survived = daemon_accepts();
            STOP.store(1, Ordering::SeqCst);
            assert_eq!(running.join().unwrap(), 0);

            assert!(survived, "the daemon was stopped by a newer client");
            assert_eq!(status, 3);
            assert!(result.client.is_null());
            assert_eq!(hook, 0);
            assert!(notice[0].contains("systemMessage"), "{notice:?}");
            let message = String::from_utf8_lossy(c_bytes(&result.message));
            for part in ["0.14.8", "0.14.6", "`mori daemon stop`"] {
                assert!(message.contains(part), "{part} not in {message}");
                assert!(notice[1].contains(part), "{part} not in {notice:?}");
            }
        });
        cbm_entry_daemon_endpoint_free(endpoint);
    }
}

#[test]
fn newer_client_leaves_an_older_permanent_daemon_running() {
    if std::env::var_os(CHILD).is_some() {
        return newer_client_meets_an_older_permanent_daemon();
    }
    use std::os::unix::fs::DirBuilderExt;
    // A socket path has to fit in about 100 bytes.
    let scratch = std::path::PathBuf::from(format!(
        "/tmp/mori-old-daemon-{}",
        std::process::id()
    ));
    for dir in ["", "home", "cache", "run"] {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(scratch.join(dir))
            .unwrap();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "--nocapture",
            "entry::roles::tests::newer_client_leaves_an_older_permanent_daemon_running",
        ])
        .env_clear()
        .env(CHILD, "1")
        .env("HOME", scratch.join("home"))
        .env("CBM_CACHE_DIR", scratch.join("cache"))
        .env("CBM_RUNTIME_DIR", scratch.join("run"))
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&scratch).unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
