use super::endpoint_test::endpoint;
use super::*;
use crate::{
    daemon_test::TempDir, ipc::native::cbm_daemon_ipc_listen as listen,
};
use std::{
    fs,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::Command,
};

struct Files {
    dir: TempDir,
    ep: Endpoint,
    socket: PathBuf,
    anchor: PathBuf,
    pending: PathBuf,
    marker: PathBuf,
}
impl Files {
    fn new(key: &CStr) -> Self {
        let dir = TempDir::new();
        let ep = endpoint(&dir, key);
        let runtime = Path::new(ep.runtime_dir.to_str().unwrap());
        let path = |name: &CStr| runtime.join(name.to_str().unwrap());
        Self {
            dir,
            socket: path(&ep.names.socket),
            anchor: path(&ep.names.anchor),
            pending: path(&ep.names.pending),
            marker: path(&ep.names.identity),
            ep,
        }
    }

    fn crash(key: &CStr, stage: i32) -> Self {
        // Each child exits inside the publication hook, before any cleanup.
        // A stage of zero exits just after a complete successful listen.
        if let Some(root) = std::env::var_os("MORI_CRASH_PARENT") {
            let stage = std::env::var("MORI_CRASH_STAGE")
                .unwrap()
                .parse::<i32>()
                .unwrap();
            let root = std::ffi::CString::new(root.as_encoded_bytes()).unwrap();
            let ep = Endpoint::new(key, Some(&root)).unwrap();
            crate::ipc::seams::CRASH_STAGE.set(stage);
            let _listener = listen(Some(&ep)).unwrap();
            std::process::exit(0);
        }
        let files = Self::new(key);
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env("MORI_CRASH_STAGE", stage.to_string())
            .env("MORI_CRASH_PARENT", &files.dir.0)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(if stage == 0 { 0 } else { 40 + stage }));
        files
    }
    fn cleanup(&self, expected: i32) {
        let startup = StartupLock::try_acquire(&self.ep).unwrap().unwrap();
        assert_eq!(
            cbm_daemon_ipc_stale_generation_cleanup(
                Some(&self.ep),
                Some(&startup)
            ),
            expected
        );
    }
    fn sockets(&self, linked: bool) {
        let a = stat(&self.anchor);
        assert!(a.file_type().is_socket());
        if linked {
            assert!(stat(&self.socket).file_type().is_socket());
            linked_pair(&self.anchor, &self.socket);
        } else {
            assert_eq!(a.nlink(), 1);
            absent(&self.socket);
        }
    }
    fn removed(&self) {
        for name in [&self.socket, &self.anchor, &self.pending, &self.marker] {
            absent(name);
        }
    }
}

fn absent(path: &Path) {
    assert_eq!(
        path.symlink_metadata().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}
fn stat(path: &Path) -> fs::Metadata {
    path.symlink_metadata().unwrap()
}
fn inode(path: &Path) -> (u64, u64) {
    let m = stat(path);
    (m.dev(), m.ino())
}
fn linked_pair(a: &Path, b: &Path) {
    assert_eq!(stat(a).nlink(), 2);
    assert_eq!(stat(b).nlink(), 2);
    assert_eq!(inode(a), inode(b));
}
fn bind(path: &Path) -> UnixListener {
    let socket = UnixListener::bind(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    socket
}

#[test]
fn publication_boundaries() {
    for stage in 1..=5 {
        let f = Files::crash(c"9f8e7d6c5b4a3210", stage);
        f.sockets(stage >= 3);
        assert_eq!(f.pending.is_file(), (2..5).contains(&stage));
        assert_eq!(f.marker.is_file(), stage >= 4);
        f.cleanup(1);
        f.removed();
    }
}

#[test]
fn record_windows() {
    for stage in 6..=9 {
        let f = Files::crash(c"1a2b3c4d5e6f7081", stage);
        let marker = stage >= 8;
        let linked = matches!(stage, 7 | 9);
        let record = if marker { &f.marker } else { &f.pending };
        let temp = record.with_added_extension("tmp");
        assert!(stat(&temp).is_file());
        if linked {
            assert!(stat(record).is_file());
            linked_pair(&temp, record);
        } else {
            assert_eq!(stat(&temp).nlink(), 1);
            absent(record);
        }
        f.sockets(marker);
        if marker {
            assert!(stat(&f.pending).is_file());
            assert_eq!(stat(&f.pending).nlink(), 1);
        } else {
            absent(&f.marker);
        }
        f.cleanup(1);
        f.removed();
        absent(&temp);
    }
}

#[test]
fn unknown_record_pair() {
    let f = Files::new(c"2b3c4d5e6f708192");
    let temp = f.pending.with_added_extension("tmp");
    fs::write(&temp, [0x5a]).unwrap();
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&temp, &f.pending).unwrap();
    let before = inode(&temp);
    linked_pair(&temp, &f.pending);
    f.cleanup(0);
    linked_pair(&temp, &f.pending);
    assert_eq!(inode(&temp), before);
}

#[test]
fn replaced_socket() {
    let f = Files::crash(c"8e7d6c5b4a392817", 5);
    fs::remove_file(&f.socket).unwrap();
    let _replacement = bind(&f.socket);
    let before = inode(&f.socket);
    f.cleanup(0);
    assert_eq!(inode(&f.socket), before);
    absent(&f.anchor);
    absent(&f.pending);
    absent(&f.marker);
}

#[test]
fn pending_without_anchor() {
    let f = Files::crash(c"7d6c5b4a39281706", 3);
    let before = inode(&f.socket);
    fs::remove_file(&f.anchor).unwrap();
    f.cleanup(0);
    assert_eq!(inode(&f.socket), before);
    absent(&f.pending);
}

#[test]
fn cleanup_requires_matching_lock() {
    let f = Files::crash(c"a1b2c3d4e5f60718", 0);
    f.sockets(true);
    assert!(stat(&f.marker).is_file());
    assert_eq!(LifetimeReservation::probe(&f.ep), Ok(None));
    assert_eq!(
        cbm_daemon_ipc_stale_generation_cleanup(Some(&f.ep), None),
        -1
    );
    let other = endpoint(&f.dir, c"a1b2c3d4e5f60719");
    let wrong = StartupLock::try_acquire(&other).unwrap().unwrap();
    assert_eq!(
        cbm_daemon_ipc_stale_generation_cleanup(Some(&f.ep), Some(&wrong)),
        -1
    );
    drop(wrong);
    f.cleanup(1);
    f.removed();
}

#[test]
fn unknown_socket() {
    let f = Files::new(c"b1c2d3e4f5061728");
    let _raw = bind(&f.socket);
    let before = inode(&f.socket);
    f.cleanup(0);
    let mut transition = LocalTransition::try_acquire(&f.ep).unwrap().unwrap();
    assert_eq!(transition.seal(), Ok(None));
    drop(transition);
    assert_eq!(inode(&f.socket), before);
    absent(&f.marker);
}

#[test]
fn markerless_linked() {
    let f = Files::new(c"d1e2f30415263748");
    let _raw = bind(&f.socket);
    fs::hard_link(&f.socket, &f.anchor).unwrap();
    linked_pair(&f.socket, &f.anchor);
    f.cleanup(1);
    f.removed();
}

#[test]
fn markerless_mismatch() {
    let f = Files::new(c"e1f2031425364758");
    let _stable = bind(&f.socket);
    let _anchor = bind(&f.anchor);
    let before = (inode(&f.socket), inode(&f.anchor));
    assert_ne!(before.0, before.1);
    f.cleanup(0);
    assert_eq!(before, (inode(&f.socket), inode(&f.anchor)));
}

#[test]
fn active_queue() {
    let f = Files::new(c"c1d2e3f405162738");
    let listener = listen(Some(&f.ep)).unwrap();
    let artifacts = || [inode(&f.socket), inode(&f.anchor), inode(&f.marker)];
    let before = artifacts();
    let clients: Vec<_> = (0..64)
        .map_while(|_| Connection::connect(&f.ep, 1))
        .collect();
    assert!(!clients.is_empty());
    f.cleanup(0);
    assert_eq!(artifacts(), before);
    drop(clients);
    listener.close();
}

fn listing(f: &Files) -> String {
    let mut entries = Vec::new();
    for entry in
        fs::read_dir(Path::new(f.ep.runtime_dir.to_str().unwrap())).unwrap()
    {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if name.contains(".lock") {
            continue;
        }
        let suffix = name
            .strip_prefix(&format!(
                "{}.",
                f.ep.names
                    .socket
                    .to_str()
                    .unwrap()
                    .strip_suffix(".sock")
                    .unwrap()
            ))
            .unwrap();
        let m = stat(&path);
        entries.push(format!(
            "{suffix} {} {:04o} {}\n",
            m.nlink(),
            m.mode() & 0o7777,
            if m.is_file() { m.len() } else { 0 }
        ));
    }
    entries.sort();
    entries.concat()
}

fn check_record(path: &Path, magic: &[u8; 8], anchor: &Path, current: bool) {
    let bytes = fs::read(path).unwrap();
    let m = stat(anchor);
    let mut expected = [0; 104];
    expected[..8].copy_from_slice(magic);
    expected[8..16].copy_from_slice(&m.dev().to_le_bytes());
    expected[16..24].copy_from_slice(&m.ino().to_le_bytes());
    if current {
        expected[24..32].copy_from_slice(&m.ctime().to_le_bytes());
        expected[32..36].copy_from_slice(&(m.ctime_nsec() as u32).to_le_bytes());
    } else {
        // Publishing the stable link changes ctime after the pending write.
        expected[24..36].copy_from_slice(&bytes[24..36]);
    }
    let name = b"cbm-0a1b2c3d4e5f6071.anc";
    expected[40..40 + name.len()].copy_from_slice(name);
    assert_eq!(bytes, expected);
}

#[test]
fn crash_artifacts() {
    let linked = "anc 2 0600 0\nsock 2 0600 0\n";
    let pending = "sock.pending 1 0600 104\n";
    for (stage,expected) in [
        (1,"anc 1 0600 0\n".to_owned()),
        (6,"anc 1 0600 0\nsock.pending.tmp 1 0600 104\n".to_owned()),
        (7,"anc 1 0600 0\nsock.pending 2 0600 104\nsock.pending.tmp 2 0600 104\n".to_owned()),
        (2,format!("anc 1 0600 0\n{pending}")),
        (3,format!("{linked}{pending}")),
        (8,format!("{linked}sock.identity.tmp 1 0600 104\n{pending}")),
        (9,format!("{linked}sock.identity 2 0600 104\nsock.identity.tmp 2 0600 104\n{pending}")),
        (4,format!("{linked}sock.identity 1 0600 104\n{pending}")),
        (5,format!("{linked}sock.identity 1 0600 104\n")),
    ] {
        let f=Files::crash(c"0a1b2c3d4e5f6071",stage);
        assert_eq!(listing(&f),expected);
        let stable=expected.contains("sock 2");
        if expected.contains("sock.pending ") {check_record(&f.pending,b"CBMPEN\x01\0",&f.anchor,!stable);}
        if expected.contains("sock.identity ") {check_record(&f.marker,b"CBMSOC\x02\0",&f.anchor,true);}
        assert_eq!(cbm_daemon_ipc_lifetime_reservation_probe(Some(&f.ep)),0);
        assert_eq!(cbm_daemon_ipc_legacy_generation_probe(Some(&f.ep)),i32::from(stable));
        let mut startup=Some(Box::new(StartupLock::try_acquire(&f.ep).unwrap().unwrap()));
        assert!(startup.as_mut().unwrap().prepare_handoff());
        assert!(cbm_daemon_ipc_startup_lock_release(Some(&mut startup)));
        assert_eq!(listing(&f),"");
    }
}

#[test]
fn occupied_artifact() {
    let f = Files::new(c"0a1b2c3d4e5f6072");
    let mut reservation = None;
    let check = |stage: &CStr, errno, path: &[u8]| {
        let (failure, found) = diagnostics::listen_failure();
        assert_eq!(found, !stage.to_bytes().is_empty());
        assert_eq!(CStr::from_bytes_until_nul(&failure.stage).unwrap(), stage);
        assert_eq!(failure.errno_value, errno);
        assert_eq!(
            CStr::from_bytes_until_nul(&failure.path)
                .unwrap()
                .to_bytes(),
            path
        );
    };
    assert!(
        cbm_daemon_ipc_listen_reserved(Some(&f.ep), Some(&mut reservation))
            .is_none()
    );
    check(c"reservation_validation", 0, b"");
    reservation = Some(Box::new(
        LifetimeReservation::try_acquire(&f.ep).unwrap().unwrap(),
    ));
    let held = ptr::from_ref(reservation.as_deref().unwrap());
    for path in [
        &f.socket,
        &f.anchor,
        &f.marker,
        &f.pending,
        &f.marker.with_added_extension("tmp"),
        &f.pending.with_added_extension("tmp"),
    ] {
        fs::write(path, [0x31]).unwrap();
        assert!(
            cbm_daemon_ipc_listen_reserved(Some(&f.ep), Some(&mut reservation))
                .is_none()
        );
        check(
            c"namespace_validation",
            libc::EEXIST,
            path.as_os_str().as_encoded_bytes(),
        );
        assert_eq!(ptr::from_ref(reservation.as_deref().unwrap()), held);
        fs::remove_file(path).unwrap();
    }
    let listener =
        cbm_daemon_ipc_listen_reserved(Some(&f.ep), Some(&mut reservation))
            .unwrap();
    assert!(reservation.is_none());
    check(c"", 0, b"");
    listener.close();
}

fn child_log() -> Option<String> {
    if std::env::var_os("MORI_IPC_LOG").is_some() {
        return None;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env("MORI_IPC_LOG", "1")
        .output()
        .unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{log}");
    Some(log)
}

#[test]
fn listen_errno() {
    if let Some(log) = child_log() {
        let (_, error) = log.split_once("msg=daemon.ipc.listen_failed").unwrap();
        assert!(
            error.contains("stage=pending_publication")
                && error.contains("errno=ENOSPC")
        );
        let (_, path) = log.split_once("expected_path=").unwrap();
        assert!(
            error.contains(&format!("path={}", path.lines().next().unwrap()))
        );
        return;
    }
    let f = Files::new(c"1828000000000001");
    eprintln!("expected_path={}.tmp", f.pending.display());
    crate::ipc::set_write_failure(libc::ENOSPC);
    assert!(listen(Some(&f.ep)).is_none());
    absent(&f.socket);
    absent(&f.pending);
}

#[test]
fn network_cache() {
    use crate::ipc::seams::set_filesystem as set;
    let fixtures = [
        (0x6969, "NFS"),
        (0xff534d42, "CIFS"),
        (0xfe534d42, "SMB2"),
        (0x0bd00bd0, "Lustre"),
        (0x47504653, "GPFS"),
    ];
    if let Some(log) = child_log() {
        let warnings: Vec<_> = log
            .lines()
            .filter(|line| line.contains("daemon.cache_root_network_fs"))
            .collect();
        assert_eq!(warnings.len(), 6, "{log}");
        for ((_, name), line) in fixtures.into_iter().zip(warnings) {
            assert!(line.contains(&format!("fs={name}")), "{line}");
            assert!(line.contains("CBM_CACHE_DIR"), "{line}");
            assert!(line.contains("path=/shared/fs/me/.cache/cbm"), "{line}");
        }
        return;
    }
    for (magic, _) in fixtures {
        set(magic);
        assert!(diagnostics::warn_if_network_cache(
            c"/shared/fs/me/.cache/cbm"
        ));
    }
    set(0x6969);
    assert!(diagnostics::warn_if_network_cache(c"/nfs/cache"));
    assert!(!diagnostics::warn_if_network_cache(c"/nfs/cache"));
    for magic in [0xef53, 0x58465342, 0x01021994] {
        set(magic);
        assert!(!diagnostics::warn_if_network_cache(c"/home/me/.cache/cbm"));
    }
}

#[test]
fn inherited_handles() {
    let f = Files::new(c"0a1b2c3d4e5f6078");
    let ep = Some(&f.ep);
    let mut startup =
        Some(Box::new(StartupLock::try_acquire(&f.ep).unwrap().unwrap()));
    let mut guard = Some(Box::new(
        ParticipantGuard::try_join(&f.ep).unwrap().unwrap(),
    ));
    let mut reservation = Some(Box::new(
        LifetimeReservation::try_acquire(&f.ep).unwrap().unwrap(),
    ));
    let listener =
        cbm_daemon_ipc_listen_reserved(ep, Some(&mut reservation)).unwrap();
    // SAFETY: the handles are idle and private to this test. The child
    // tests inherited ownership and exits without unwinding the harness.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        let mut failed = 0;
        if cbm_daemon_ipc_startup_lock_release(Some(&mut startup)) {
            failed |= 1;
        }
        if cbm_daemon_ipc_participant_guard_release(Some(&mut guard)) {
            failed |= 2;
        }
        if cbm_daemon_ipc_stale_generation_cleanup(ep, startup.as_deref()) != -1
        {
            failed |= 4;
        }
        if listener.accept(0).is_ok() {
            failed |= 8;
        }
        if cbm_daemon_ipc_listener_touch(Some(&listener), guard.as_deref()) != 0
        {
            failed |= 16;
        }
        if cbm_daemon_ipc_participant_guard_touch(ep, guard.as_deref()) != 0 {
            failed |= 32;
        }
        listener.close();
        // SAFETY: leave all remaining cleanup to the parent.
        unsafe { libc::_exit(failed) };
    }
    super::process_test::wait_child(pid);
    assert_eq!(
        listing(&f),
        "anc 2 0600 0\nsock 2 0600 0\nsock.identity 1 0600 104\n"
    );
    assert_eq!(listener.touch(guard.as_deref()), Ok(Some(())));
    drop(Connection::connect(&f.ep, 1000).unwrap());
    listener.close();
    assert!(cbm_daemon_ipc_participant_guard_release(Some(&mut guard)));
    assert!(cbm_daemon_ipc_startup_lock_release(Some(&mut startup)));
    assert_eq!(listing(&f), "");
}
