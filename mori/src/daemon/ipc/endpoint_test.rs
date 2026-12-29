use super::*;
use crate::daemon_test::TempDir;
use crate::ipc::native::cbm_daemon_ipc_listen as listen;
use std::fs;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;

pub(super) fn endpoint(dir: &TempDir, key: &CStr) -> Endpoint {
    Endpoint::new(key, Some(&dir.path(""))).unwrap()
}

#[test]
fn instance_namespace() {
    let dir = TempDir::new();
    let a = endpoint(&dir, c"0123456789abcdef");
    let b = endpoint(&dir, c"fedcba9876543210");
    assert_eq!(a.address, endpoint(&dir, c"0123456789abcdef").address);
    assert_ne!(a.address, b.address);
    assert!(a.address.to_str().unwrap().contains("0123456789abcdef"));
    assert!(b.address.to_str().unwrap().contains("fedcba9876543210"));
    assert_eq!(
        Path::new(a.runtime_dir.to_str().unwrap()).parent().unwrap(),
        dir.0.canonicalize().unwrap()
    );
    assert!(Endpoint::new(c"../../not-a-key", Some(&dir.path(""))).is_none());
}

#[test]
fn relative_parent() {
    // Isolate chdir from the rest of the test harness.
    let dir = TempDir::new();
    if std::env::var_os("MORI_RELATIVE_PARENT").is_none() {
        let status =
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .current_dir(&dir.0)
                .env("MORI_RELATIVE_PARENT", "1")
                .status()
                .unwrap();
        assert!(status.success());
        return;
    }
    let ep = Endpoint::new(c"0a1b2c3d4e5f6071", Some(c".")).unwrap();
    assert_eq!(
        Path::new(ep.runtime_dir.to_str().unwrap())
            .parent()
            .unwrap(),
        std::env::current_dir().unwrap()
    );
    std::env::set_current_dir(&dir.0).unwrap();
    let listener = listen(Some(&ep)).unwrap();
    assert!(Path::new(ep.address.to_str().unwrap()).is_absolute());
    drop(Connection::connect(&ep, 500).unwrap());
    listener.close();
}

#[test]
fn reject_uppercase() {
    let dir = TempDir::new();
    assert!(Endpoint::new(c"ABCDEF0123456789", Some(&dir.path(""))).is_none());
}

#[test]
fn saturated_listener() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"13579bdf13579bdf");
    let probe = || cbm_daemon_ipc_lifetime_reservation_probe(Some(&ep));
    assert_eq!(probe(), 0);
    let first = listen(Some(&ep)).unwrap();
    assert_eq!(probe(), 1);
    let clients: Vec<_> =
        (0..64).map_while(|_| Connection::connect(&ep, 1)).collect();
    assert!(!clients.is_empty());
    assert!(listen(Some(&ep)).is_none());
    assert_eq!(probe(), 1);
    drop(clients);
    first.close();
    assert_eq!(probe(), 0);
    listen(Some(&ep)).unwrap().close();
}

#[test]
fn lost_runtime_files() {
    let key = c"2178a2178a2178a0";
    let dir = TempDir::new();
    let ep = endpoint(&dir, key);
    let listener = listen(Some(&ep)).unwrap();
    let marker = Path::new(ep.runtime_dir.to_str().unwrap())
        .join("cbm-2178a2178a2178a0.sock.identity");
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o000)).unwrap();
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        assert_eq!(listener.touch(None), Ok(Some(())));
    } else {
        assert_eq!(listener.touch(None), Err(Refused));
    }
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(listener.touch(None), Ok(Some(())));
    listener.close();
    // Each tampered marker leaves behind a socket pair. Use a fresh
    // directory per case so later listens never encounter those artifacts.
    for (suffix, loss) in [
        ("lifetime.lock", "unlink"),
        ("lock", "unlink"),
        ("sock.identity", "unlink"),
        ("sock.identity", "replace"),
        ("sock.identity", "symlink"),
    ] {
        let dir = TempDir::new();
        let ep = endpoint(&dir, key);
        let listener = listen(Some(&ep)).unwrap();
        let path = Path::new(ep.runtime_dir.to_str().unwrap())
            .join(format!("cbm-2178a2178a2178a0.{suffix}"));
        let stale = libc::timespec {
            tv_sec: 1_000_000_000,
            tv_nsec: 0,
        };
        let name =
            std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name is terminated and times contains both timestamps.
        assert_eq!(
            unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    name.as_ptr(),
                    [stale; 2].as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            },
            0
        );
        assert_eq!(listener.touch(None), Ok(Some(())));
        let stat = path.metadata().unwrap();
        assert!(stat.atime() > 1_000_000_000 && stat.mtime() > 1_000_000_000);
        let original =
            (loss == "replace").then(|| fs::File::open(&path).unwrap());
        fs::remove_file(&path).unwrap();
        match loss {
            "replace" => {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)
                    .unwrap();
            }
            "symlink" => symlink("/dev/null", &path).unwrap(),
            _ => {}
        }
        drop(original);
        assert_eq!(listener.touch(None), Ok(None));
        listener.close();
    }
}

#[test]
fn lifetime_transfer() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"1029384756abcdef");
    let mut startup = StartupLock::try_acquire(&ep).unwrap().unwrap();
    assert!(startup.prepare_handoff());
    let mut participant =
        Some(Box::new(ParticipantGuard::try_join(&ep).unwrap().unwrap()));
    let mut reservation = Some(Box::new(
        LifetimeReservation::try_acquire(&ep).unwrap().unwrap(),
    ));
    drop(startup);
    let probe = || cbm_daemon_ipc_lifetime_reservation_probe(Some(&ep));
    assert_eq!(probe(), 1);
    assert!(listen(Some(&ep)).is_none());
    let listener =
        cbm_daemon_ipc_listen_reserved(Some(&ep), Some(&mut reservation))
            .unwrap();
    assert!(reservation.is_none());
    assert_eq!(probe(), 1);
    drop(Connection::connect(&ep, 500).unwrap());
    listener.close();
    assert!(cbm_daemon_ipc_participant_guard_release(Some(
        &mut participant
    )));
    assert!(participant.is_none());
    assert_eq!(probe(), 0);
}

#[test]
fn null_arguments() {
    let dir = TempDir::new();
    let key = c"0a1b2c3d4e5f6073";
    let ep = Box::into_raw(Box::new(endpoint(&dir, key)));
    // SAFETY: the raw handle stays allocated until after the last transition.
    let endpoint = Some(unsafe { &*ep });
    let mut startup = None;
    let mut guard = None;
    let mut transition = None;
    // SAFETY: the ABI accepts null handles, pointers and output slots.
    // All non-null inputs are C strings or live handles. Output slots stay
    // writable through the calls. Only the transition retains a borrow.
    unsafe {
        assert!(
            cbm_daemon_ipc_endpoint_new(ptr::null(), dir.path("").as_ptr())
                .is_none()
        );
        for path in [c"", c"/nonexistent-mori-parent"] {
            assert!(
                cbm_daemon_ipc_endpoint_new(key.as_ptr(), path.as_ptr())
                    .is_none()
            );
        }
        assert!(cbm_daemon_ipc_endpoint_address(None).is_null());
        assert!(cbm_daemon_ipc_endpoint_runtime_dir(None).is_null());
        cbm_daemon_ipc_endpoint_free(None);
        assert_eq!(
            cbm_daemon_ipc_private_lock_directory_new(
                None,
                &mut ptr::null_mut()
            ),
            LOCK_UNSAFE
        );
        assert_eq!(
            cbm_daemon_ipc_private_lock_directory_new(endpoint, ptr::null_mut()),
            LOCK_UNSAFE
        );
        assert!(!cbm_daemon_ipc_listen_failure_detail(ptr::null_mut()));
        assert!(!cbm_daemon_ipc_warn_if_network_cache_root(ptr::null()));
        assert!(!cbm_daemon_ipc_warn_if_network_cache_root(c"".as_ptr()));
        assert_eq!(
            cbm_daemon_ipc_lifetime_reservation_try_acquire(None, &mut None),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_lifetime_reservation_try_acquire(
                endpoint,
                ptr::null_mut()
            ),
            -1
        );
        assert_eq!(cbm_daemon_ipc_lifetime_reservation_probe(None), -1);
        cbm_daemon_ipc_lifetime_reservation_release(None);
        assert!(cbm_daemon_ipc_listen_reserved(None, None).is_none());
        assert!(cbm_daemon_ipc_listen_reserved(endpoint, None).is_none());
        assert_eq!(cbm_daemon_ipc_listener_touch(None, None), 0);
        cbm_daemon_ipc_listener_close(None);
        assert_eq!(cbm_daemon_ipc_stale_generation_cleanup(endpoint, None), -1);
        assert_eq!(cbm_daemon_ipc_legacy_generation_probe(None), -1);
        assert_eq!(
            cbm_daemon_ipc_startup_lock_try_acquire(None, &mut startup),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_startup_lock_try_acquire(endpoint, ptr::null_mut()),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_generation_probe_under_startup_lock(endpoint, None),
            -1
        );
        assert!(!cbm_daemon_ipc_startup_lock_prepare_handoff(None));
        assert!(!cbm_daemon_ipc_startup_lock_release(None));
        assert!(cbm_daemon_ipc_startup_lock_release(Some(&mut startup)));
        assert_eq!(
            cbm_daemon_ipc_participant_guard_try_join(None, &mut guard),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_participant_guard_try_join(endpoint, ptr::null_mut()),
            -1
        );
        assert!(!cbm_daemon_ipc_participant_guard_release(None));
        assert!(cbm_daemon_ipc_participant_guard_release(Some(&mut guard)));
        assert_eq!(cbm_daemon_ipc_participant_guard_touch(endpoint, None), 0);
        assert_eq!(
            cbm_daemon_ipc_local_transition_try_acquire(None, &mut transition),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_local_transition_try_acquire(
                endpoint,
                ptr::null_mut()
            ),
            -1
        );
        assert_eq!(cbm_daemon_ipc_local_transition_seal_legacy(None), -1);
        assert!(!cbm_daemon_ipc_local_transition_begin_work(None));
        assert_eq!(cbm_daemon_ipc_local_transition_try_release(None), -1);
        assert_eq!(
            cbm_daemon_ipc_local_transition_try_release(Some(&mut transition)),
            1
        );
        assert!(!cbm_daemon_ipc_local_transition_release(None));
        assert_eq!(cbm_daemon_ipc_accept(None, 0, &mut None), -1);
        assert!(cbm_daemon_ipc_connect(None, 0).is_none());
        cbm_daemon_ipc_connection_close(None);
        cbm_daemon_ipc_connection_drain(None, 0);
        cbm_daemon_ipc_connection_interrupt(None);
        assert_eq!(cbm_daemon_ipc_connection_peer_pid(None), 0);
        assert!(!cbm_daemon_ipc_send_frame(None, 1, 0, ptr::null(), 0));
        assert_eq!(
            cbm_daemon_ipc_receive_frame(
                None,
                0,
                &mut NativeFrame::default(),
                &mut ptr::null_mut()
            ),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_local_transition_try_acquire(
                endpoint,
                &mut transition
            ),
            1
        );
        assert!(!cbm_daemon_ipc_local_transition_begin_work(
            transition.as_deref_mut()
        ));
        assert_eq!(
            cbm_daemon_ipc_startup_lock_try_acquire(endpoint, &mut startup),
            0
        );
        for _ in 0..2 {
            assert_eq!(
                cbm_daemon_ipc_local_transition_seal_legacy(
                    transition.as_deref_mut()
                ),
                1
            );
        }
        assert!(cbm_daemon_ipc_local_transition_begin_work(
            transition.as_deref_mut()
        ));
        assert!(!cbm_daemon_ipc_local_transition_begin_work(
            transition.as_deref_mut()
        ));
        assert_eq!(
            cbm_daemon_ipc_local_transition_seal_legacy(
                transition.as_deref_mut()
            ),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_startup_lock_try_acquire(endpoint, &mut startup),
            1
        );
        assert_eq!(
            cbm_daemon_ipc_local_transition_try_release(Some(&mut transition)),
            1
        );
        assert!(transition.is_none());
        assert_eq!(
            cbm_daemon_ipc_generation_probe_under_startup_lock(
                endpoint,
                startup.as_deref()
            ),
            0
        );
        assert!(cbm_daemon_ipc_startup_lock_prepare_handoff(
            startup.as_deref_mut()
        ));
        assert_eq!(
            cbm_daemon_ipc_generation_probe_under_startup_lock(
                endpoint,
                startup.as_deref()
            ),
            -1
        );
        assert!(cbm_daemon_ipc_startup_lock_release(Some(&mut startup)));
        drop(Box::from_raw(ep));
    }
}

#[test]
fn descriptors() {
    fn snapshot() -> std::collections::BTreeSet<c_int> {
        // SAFETY: F_GETFD reports EBADF for unused descriptor numbers.
        (0..512)
            .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } >= 0)
            .collect()
    }
    let dir = TempDir::new();
    let before = snapshot();
    let ep = endpoint(&dir, c"0a1b2c3d4e5f6077");
    let listener = listen(Some(&ep)).unwrap();
    let client = Connection::connect(&ep, 1000).unwrap();
    let server = listener.accept(1000).unwrap().unwrap();
    let mut startup =
        Some(Box::new(StartupLock::try_acquire(&ep).unwrap().unwrap()));
    let mut directory = ptr::null_mut();
    // SAFETY: directory is a writable handle slot.
    assert_eq!(
        unsafe {
            cbm_daemon_ipc_private_lock_directory_new(Some(&ep), &mut directory)
        },
        LOCK_OK
    );
    let during = snapshot();
    assert_eq!(during.len(), before.len() + 11);
    for fd in during.difference(&before) {
        // SAFETY: F_GETFD needs no additional argument.
        assert_ne!(
            unsafe { libc::fcntl(*fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }
    assert!(LifetimeReservation::try_acquire(&ep).unwrap().is_none());
    assert!(LocalTransition::try_acquire(&ep).unwrap().is_none());
    assert_eq!(
        cbm_daemon_ipc_stale_generation_cleanup(Some(&ep), startup.as_deref()),
        0
    );
    assert_eq!(cbm_daemon_ipc_legacy_generation_probe(Some(&ep)), 1);
    assert_eq!(cbm_daemon_ipc_lifetime_reservation_probe(Some(&ep)), 1);
    assert_eq!(listener.touch(None), Ok(Some(())));
    assert_eq!(snapshot(), during);
    // SAFETY: this is the opaque directory returned by the successful call.
    unsafe {
        crate::project_lock::close_test_directory(directory);
    }
    assert!(cbm_daemon_ipc_startup_lock_release(Some(&mut startup)));
    drop((client, server));
    listener.close();
    fs::write(dir.0.join("file"), [0x31]).unwrap();
    assert!(!private_dir::secure_private_directory(&dir.path("file")));
    assert!(
        private_dir::open_private_log(&dir.path("file"), c"x.log", 1).is_none()
    );
    assert!(Connection::connect(&ep, 0).is_none());
    drop(ep);
    assert_eq!(snapshot(), before);
}
