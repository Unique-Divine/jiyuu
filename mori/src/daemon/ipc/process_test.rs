use super::endpoint_test::endpoint;
use super::*;
use crate::daemon_test::TempDir;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

fn exchange(
    key: &CStr,
    parent: impl FnOnce(&Endpoint, UnixStream),
    child: impl FnOnce(&Endpoint, UnixStream),
) {
    let timed = |stream: UnixStream| {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
    };
    if let Some(root) = std::env::var_os("MORI_IPC_PARENT") {
        let root = std::ffi::CString::new(root.as_encoded_bytes()).unwrap();
        let ep = Endpoint::new(key, Some(&root)).unwrap();
        // SAFETY: stdin in this process is the peer socket. Own a duplicate.
        let fd = unsafe { libc::dup(0) };
        assert!(fd >= 0);
        // SAFETY: the duplicate is live and has no other owner.
        child(&ep, timed(unsafe { UnixStream::from_raw_fd(fd) }));
        return;
    }
    let dir = TempDir::new();
    let ep = endpoint(&dir, key);
    let (local, remote) = UnixStream::pair().unwrap();
    let mut proc = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env("MORI_IPC_PARENT", &dir.0)
        .stdin(Stdio::from(OwnedFd::from(remote)))
        .spawn()
        .unwrap();
    parent(&ep, timed(local));
    assert!(proc.wait().unwrap().success());
}

fn expect(stream: &mut UnixStream, value: u8) {
    let mut got = [0];
    stream.read_exact(&mut got).unwrap();
    assert_eq!(got, [value]);
}

#[test]
fn cross_process_startup() {
    exchange(
        c"6666777788889999",
        |ep, mut peer| {
            let lock = StartupLock::try_acquire(ep).unwrap().unwrap();
            peer.write_all(&[1]).unwrap();
            expect(&mut peer, 0);
            drop(lock);
            peer.write_all(&[2]).unwrap();
            expect(&mut peer, 1);
        },
        |ep, mut peer| {
            for step in [1, 2] {
                expect(&mut peer, step);
                let lock = StartupLock::try_acquire(ep).unwrap();
                peer.write_all(&[u8::from(lock.is_some())]).unwrap();
            }
        },
    );
}

fn held_after(key: &CStr, action: impl FnOnce(&Endpoint)) {
    exchange(
        key,
        |ep, mut peer| {
            let lifetime =
                LifetimeReservation::try_acquire(ep).unwrap().unwrap();
            action(ep);
            peer.write_all(&[1]).unwrap();
            expect(&mut peer, 1);
            drop(lifetime);
            assert_eq!(LifetimeReservation::probe(ep), Ok(None));
        },
        |ep, mut peer| {
            expect(&mut peer, 1);
            let path = Path::new(ep.runtime_dir.to_str().unwrap())
                .join(ep.names.lifetime_lock.to_str().unwrap());
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            // SAFETY: a zeroed flock covers the whole file from offset zero.
            let mut lock: libc::flock = unsafe { std::mem::zeroed() };
            lock.l_type = libc::F_WRLCK as _;
            lock.l_whence = libc::SEEK_SET as _;
            loop {
                // SAFETY: the file and flock live through the nonblocking call.
                assert_eq!(
                    unsafe {
                        libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock)
                    },
                    -1
                );
                let err =
                    std::io::Error::last_os_error().raw_os_error().unwrap();
                if err == libc::EINTR {
                    continue;
                }
                assert!(matches!(err, libc::EAGAIN | libc::EACCES));
                break;
            }
            peer.write_all(&[1]).unwrap();
        },
    );
}

#[test]
fn probes_keep_lock() {
    held_after(c"c1c1d2d2e3e3f4f4", |ep| {
        for _ in 0..2 {
            assert_eq!(LifetimeReservation::probe(ep), Ok(Some(())));
        }
    });
}

#[test]
fn reacquire_keeps_lock() {
    held_after(c"a1a1b2b2c3c3d4d4", |ep| {
        assert!(LifetimeReservation::try_acquire(ep).unwrap().is_none());
    });
}

#[test]
fn child_handoff() {
    exchange(
        c"6b6b7c7c8d8d9e9e",
        |ep, mut peer| {
            let mut lock = StartupLock::try_acquire(ep).unwrap().unwrap();
            assert!(lock.prepare_handoff());
            peer.write_all(&[1]).unwrap();
            expect(&mut peer, 1);
            drop(lock);
            let path = Path::new(ep.runtime_dir.to_str().unwrap())
                .join(ep.names.legacy_lock.to_str().unwrap());
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            // SAFETY: the file stays open until after both lock attempts.
            let acquire = || unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)
            };
            assert_eq!(acquire(), -1);
            assert_eq!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::WouldBlock
            );
            peer.write_all(&[1]).unwrap();
            expect(&mut peer, 1);
            assert_eq!(acquire(), 0);
        },
        |ep, mut peer| {
            expect(&mut peer, 1);
            let mut guard =
                Some(Box::new(ParticipantGuard::try_join(ep).unwrap().unwrap()));
            peer.write_all(&[1]).unwrap();
            expect(&mut peer, 1);
            assert!(cbm_daemon_ipc_participant_guard_release(Some(&mut guard)));
            assert!(guard.is_none());
            peer.write_all(&[1]).unwrap();
        },
    );
}

pub(super) fn wait_child(pid: libc::pid_t) {
    assert!(pid > 0, "{}", std::io::Error::last_os_error());
    let mut status = 0;
    loop {
        // SAFETY: pid identifies our child and status is writable.
        let result = unsafe { libc::waitpid(pid, &mut status, 0) };
        if result == pid {
            break;
        }
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::Interrupted
        );
    }
    assert!(libc::WIFEXITED(status));
    assert_eq!(libc::WEXITSTATUS(status), 0);
}

#[test]
fn reject_inherited_reservation() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"6a6a7b7b8c8c9d9d");
    let mut reservation = Some(Box::new(
        LifetimeReservation::try_acquire(&ep).unwrap().unwrap(),
    ));
    let held = ptr::from_ref(reservation.as_deref().unwrap());
    // SAFETY: this isolated test has no worker threads or concurrent IPC
    // operations. The child reports by exit status without unwinding.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        let result =
            cbm_daemon_ipc_listen_reserved(Some(&ep), Some(&mut reservation));
        let ok = result.is_none()
            && reservation.as_deref().is_some_and(|r| ptr::eq(r, held));
        cbm_daemon_ipc_lifetime_reservation_release(reservation);
        // SAFETY: do not execute the parent's test or fixture cleanup.
        unsafe { libc::_exit(i32::from(!ok)) };
    }
    wait_child(pid);
    assert_eq!(LifetimeReservation::probe(&ep), Ok(Some(())));
    let listener =
        cbm_daemon_ipc_listen_reserved(Some(&ep), Some(&mut reservation))
            .unwrap();
    assert!(reservation.is_none());
    listener.close();
    assert_eq!(LifetimeReservation::probe(&ep), Ok(None));
}

#[cfg(target_os = "linux")]
#[test]
fn user_namespace() {
    use std::os::unix::process::CommandExt;
    if let Some(path) = std::env::var_os("MORI_USERNS_PROBE") {
        let path = std::ffi::CString::new(path.as_encoded_bytes()).unwrap();
        assert!(private_dir::secure_private_directory(&path));
        return;
    }
    // Keep a root-owned sticky ancestor in the path even when TMPDIR
    // points into the caller's home.
    let dir = TempDir::under(std::path::Path::new("/tmp"));
    let uid = sys::euid();
    let line = format!("{uid} {uid} 1");
    let mut cmd = Command::new("/proc/self/exe");
    cmd.args([
        "--exact",
        std::thread::current().name().unwrap(),
        "--nocapture",
    ])
    .env("MORI_USERNS_PROBE", dir.0.join("x"));
    // SAFETY: the pre-exec callback uses only raw syscalls, pointers to
    // live bytes and _exit. The mapped process starts a fresh test harness.
    unsafe {
        cmd.pre_exec(move || {
            if libc::unshare(libc::CLONE_NEWUSER) != 0 {
                libc::_exit(2);
            }
            let write = |path: &CStr, bytes: &[u8]| {
                let fd =
                    libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd < 0 {
                    return false;
                }
                let n = libc::write(fd, bytes.as_ptr().cast(), bytes.len());
                libc::close(fd);
                n == bytes.len() as isize
            };
            write(c"/proc/self/setgroups", b"deny");
            if !write(c"/proc/self/uid_map", line.as_bytes()) {
                libc::_exit(2);
            }
            Ok(())
        });
    }
    match cmd.status().unwrap().code() {
        Some(0) => assert!(dir.0.join("x").is_dir()),
        Some(2) => eprintln!(
            "Skipping the user namespace probe because the kernel refused creation or mapping"
        ),
        status => panic!("user namespace probe failed {status:?}"),
    }
}
