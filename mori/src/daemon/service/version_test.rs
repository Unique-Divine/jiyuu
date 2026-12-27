use super::*;
use crate::daemon_test::TempDir;
use std::{fs, os::unix::fs::symlink, sync::mpsc, thread, time::Duration};

const A: &CStr =
    c"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &CStr =
    c"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &CStr =
    c"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn identity(version: &'static CStr, build: &'static CStr) -> Identity {
    Identity {
        version: version.as_ptr(),
        build: build.as_ptr(),
        cache: ptr::null(),
        protocol: 3,
    }
}

fn compare(
    active: &Identity,
    requested: &Identity,
    expected: c_int,
) -> NativeConflict {
    let mut out =
        NativeConflict::new(INVALID, &Peer::default(), &Peer::default());
    // SAFETY: all identity fields point to static strings or null.
    assert_eq!(
        unsafe { cbm_daemon_hello_compare(active, requested, &mut out) },
        expected
    );
    out
}

fn conflict(version: &'static CStr, build: &'static CStr) -> NativeConflict {
    let mut requested = identity(version, build);
    requested.protocol = 4;
    compare(
        &identity(c"2.3.1", A),
        &requested,
        Reason::Protocol as c_int,
    )
}

#[test]
fn stable_rendezvous_key() {
    for _ in 0..2 {
        let mut key = [0; KEY_CAP];
        // SAFETY: key holds KEY_CAP bytes.
        assert!(unsafe { cbm_daemon_rendezvous_key(key.as_mut_ptr()) });
        assert_eq!(key.map(|v| v as u8), *b"c888acc3ae367a1e\0");
    }
    // SAFETY: null is a rejected output.
    assert!(!unsafe { cbm_daemon_rendezvous_key(ptr::null_mut()) });
}

#[test]
fn fingerprints_exact_bytes() {
    let dir = TempDir::new();
    fs::write(dir.0.join("build-a.bin"), "same-version-build-a").unwrap();
    fs::write(dir.0.join("build-b.bin"), "same-version-build-b").unwrap();
    let hash = |file| {
        let mut out = [0; FINGERPRINT_CAP];
        // SAFETY: path and output live through the call.
        assert!(unsafe {
            cbm_daemon_build_fingerprint_file(
                dir.path(file).as_ptr(),
                out.as_mut_ptr(),
            )
        });
        let bytes = out.map(|v| v as u8);
        let digest = text(&bytes).unwrap();
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        digest.to_owned()
    };
    let first = hash("build-a.bin");
    assert_eq!(first, hash("build-a.bin"));
    assert_ne!(first, hash("build-b.bin"));
    assert_eq!(
        first,
        "d991bef01d00b711a1616d0cb2cfddbd85a979f809be05db7ea6ba3d16585f7f"
    );
    let parent = dir.path("");
    for path in [parent.as_ptr(), c"".as_ptr(), ptr::null()] {
        let mut out = [1; FINGERPRINT_CAP];
        // SAFETY: inputs are live strings or null, output has full capacity.
        assert!(!unsafe {
            cbm_daemon_build_fingerprint_file(path, out.as_mut_ptr())
        });
        assert_eq!(out[0], 0);
    }
}

#[test]
fn same_protocol() {
    let active = identity(c"2.4.0", A);
    compare(&active, &active, COMPATIBLE);
    compare(&active, &identity(c"2.5.0", B), COMPATIBLE);
}

#[test]
fn protocol_and_legacy_conflicts() {
    let mut c = conflict(c"2.4.0", B);
    assert_eq!(text(&c.active_version), Some("2.3.1"));
    assert_eq!(text(&c.requested_version), Some("2.4.0"));
    assert_eq!(c.active_build, A.to_bytes_with_nul());
    assert_eq!(c.requested_build, B.to_bytes_with_nul());
    assert_eq!((c.active_protocol, c.requested_protocol), (3, 4));
    let message = |c: &NativeConflict| {
        let mut out = [0; 512];
        // SAFETY: the conflict and full output buffer live through the call.
        assert!(unsafe {
            cbm_daemon_conflict_format(c, out.as_mut_ptr(), out.len())
        });
        text(&out.map(|v| v as u8)).unwrap().to_owned()
    };
    assert_eq!(
        message(&c),
        "this client (Mori 2.4.0, daemon protocol 4) cannot use the running daemon (Mori 2.3.1, daemon protocol 3). Run `mori daemon stop`, then retry."
    );
    c.status = Reason::Build as c_int;
    assert_eq!(
        message(&c),
        "this client (Mori 2.4.0, build bbbbbbbbbbbb) cannot use the running daemon (Mori 2.3.1, build aaaaaaaaaaaa), which only accepts clients of its own build. Run `mori daemon stop`, then retry."
    );
}

#[test]
fn known_cache_mismatch() {
    let mut active = identity(c"2.4.0", A);
    let mut requested = identity(c"2.4.0", A);
    requested.cache = B.as_ptr();
    compare(&active, &requested, COMPATIBLE);
    active.cache = C.as_ptr();
    compare(&active, &requested, Reason::CacheRoot as c_int);
    active.cache = B.as_ptr();
    compare(&active, &requested, COMPATIBLE);
}

#[test]
fn invalid_build() {
    let active = identity(c"2.4.0", A);
    for build in [ptr::null(), c"not-a-sha256".as_ptr()] {
        compare(&active, &Identity { build, ..active }, INVALID);
    }
}

fn append_log(dir: &TempDir, c: &NativeConflict, cap: usize) -> bool {
    // SAFETY: path and conflict live through the call.
    unsafe {
        cbm_daemon_conflict_log_append(dir.path("daemon.log").as_ptr(), c, cap)
    }
}

#[test]
fn private_log_rotates() {
    let dir = TempDir::new();
    let log = dir.0.join("daemon.log");
    assert!(append_log(&dir, &conflict(c"2.4.0", B), 4096));
    let size = fs::metadata(&log).unwrap().len();
    assert!(size > 0);
    for path in [&log, &dir.0.join("daemon.log.lock")] {
        let meta = path.symlink_metadata().unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.mode() & 0o777, 0o600);
        // SAFETY: geteuid has no preconditions.
        assert_eq!(meta.uid(), unsafe { libc::geteuid() });
    }
    assert!(append_log(&dir, &conflict(c"2.5.0", C), size as usize + 1));
    let old = fs::read_to_string(dir.0.join("daemon.log.1")).unwrap();
    for part in [
        r#""event":"daemon.version_conflict""#,
        r#""active_version":"2.3.1""#,
        r#""requested_version":"2.4.0""#,
        A.to_str().unwrap(),
        B.to_str().unwrap(),
    ] {
        assert!(old.contains(part));
    }
    let current = fs::read_to_string(log).unwrap();
    assert!(current.contains(r#""requested_version":"2.5.0""#));
    assert!(current.contains(C.to_str().unwrap()));
}

#[test]
fn exact_log_record() {
    let dir = TempDir::new();
    let log = dir.0.join("daemon.log");
    let mut c = conflict(c"2 \"q\" \\", B);
    c.active_cache.copy_from_slice(C.to_bytes_with_nul());
    c.requested_cache.copy_from_slice(A.to_bytes_with_nul());
    let a = A.to_str().unwrap();
    let b = B.to_str().unwrap();
    let cache = C.to_str().unwrap();
    for (reason, fields) in [
        (
            Reason::CacheRoot,
            format!(
                r#""reason":"cache_root","active_cache":"{cache}","requested_cache":"{a}""#
            ),
        ),
        (Reason::Protocol, r#""reason":"protocol_abi""#.to_owned()),
    ] {
        c.status = reason as c_int;
        if log.exists() {
            fs::remove_file(&log).unwrap();
        }
        assert!(append_log(&dir, &c, 4096));
        let record = fs::read_to_string(&log).unwrap();
        let prefix = r#"{"event":"daemon.version_conflict","timestamp_unix_s":"#;
        let (time, rest) = record
            .strip_prefix(prefix)
            .unwrap()
            .split_once(',')
            .unwrap();
        assert!(time.len() >= 10 && time.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(
            rest,
            format!(
                r#"{fields},"active_version":"2.3.1","active_build":"{a}","requested_version":"2 \"q\" \\","requested_build":"{b}"}}
"#
            )
        );
    }
    let complete = fs::read(&log).unwrap();
    assert!(!append_log(&dir, &c, 0));
    c.active_version[0] = b'\n';
    assert!(!append_log(&dir, &c, 4096));
    c.active_version[0] = b'2';
    assert_eq!(fs::read(&log).unwrap(), complete);
    fs::write(&log, r#"{"torn":"#).unwrap();
    assert!(!append_log(&dir, &c, 4096));
}

#[test]
fn rotation_serializes_writers() {
    use conflict_log::Stage;
    let dir = TempDir::new();
    assert!(append_log(&dir, &conflict(c"2.4.0", B), 8192));
    let log = dir.0.join("daemon.log");
    fs::write(&log, format!("{}\n", "x".repeat(3999))).unwrap();
    let path = dir.path("daemon.log");
    let record = |version, build| {
        conflict(version, build)
            .get()
            .unwrap()
            .record(1_700_000_000)
            .unwrap()
    };
    let first = record(c"2.5.0", B);
    let second = record(c"2.6.0", C);
    let timeout = Duration::from_secs(2);
    thread::scope(|scope| {
        let (locked, wait_locked) = mpsc::channel();
        let (attempt, wait_attempt) = mpsc::channel();
        let path = path.as_c_str();
        scope.spawn(move || {
            conflict_log::append(path, first.as_bytes(), 4096, |stage| {
                if matches!(stage, Stage::AfterLock) {
                    locked.send(()).unwrap();
                    wait_attempt.recv_timeout(timeout).unwrap();
                }
            })
            .unwrap();
        });
        wait_locked.recv_timeout(timeout).unwrap();
        conflict_log::append(path, second.as_bytes(), 4096, |stage| {
            if matches!(stage, Stage::BeforeLock) {
                attempt.send(()).unwrap();
            }
        })
        .unwrap();
    });
    let current = fs::read_to_string(log).unwrap();
    assert!(current.contains(r#""requested_version":"2.5.0""#));
    assert!(current.contains(r#""requested_version":"2.6.0""#));
}

fn reject_link(name: &str) {
    let dir = TempDir::new();
    let victim = dir.0.join("victim.txt");
    fs::write(&victim, "must-remain-unchanged").unwrap();
    symlink(&victim, dir.0.join(name)).unwrap();
    assert!(!append_log(&dir, &conflict(c"2.4.0", B), 4096));
    assert_eq!(fs::read_to_string(victim).unwrap(), "must-remain-unchanged");
}

#[test]
fn symlink_destination() {
    reject_link("daemon.log");
}

#[test]
fn symlink_sidecar() {
    reject_link("daemon.log.lock");
}
