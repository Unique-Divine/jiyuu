use super::*;
use crate::daemon_bootstrap::{put, start_test::Fixture, text};
use crate::daemon_test::TempDir;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
};

fn formatted<const N: usize>(
    failure: *const StartFailure,
    logs: *const c_char,
) -> String {
    let mut out = [0; N];
    // SAFETY: both inputs are live or null and the output holds N bytes.
    unsafe {
        cbm_daemon_bootstrap_start_failure_format(
            failure,
            logs,
            out.as_mut_ptr(),
            N,
        );
    }
    std::str::from_utf8(text(&out.map(|v| v as u8)))
        .unwrap()
        .to_owned()
}

#[test]
fn exact_failure_text() {
    let mut failure = StartFailure::default();
    put(&mut failure.component, b"runtime");
    let logs = c"/logs".as_ptr();
    let none = std::ptr::null();
    assert_eq!(
        formatted::<256>(&failure, logs),
        "CBM daemon failed to start: runtime failed; see /logs/cbm-daemon.log"
    );
    failure.component[0] = 0;
    assert_eq!(
        formatted::<256>(&failure, none),
        "CBM daemon failed to start: startup failed; see the daemon log"
    );
    put(&mut failure.stage, b"bind");
    put(&mut failure.path, b"/run/x");
    assert_eq!(
        formatted::<256>(&failure, c"".as_ptr()),
        "CBM daemon failed to start: bind failed at /run/x; see the daemon log"
    );
    failure.errno = libc::EACCES;
    // SAFETY: EACCES has a terminated system error description.
    let reason = unsafe { CStr::from_ptr(libc::strerror(libc::EACCES)) }
        .to_string_lossy();
    assert_eq!(
        formatted::<256>(&failure, logs),
        format!(
            "CBM daemon failed to start: bind failed with EACCES ({reason}) at /run/x; see /logs/cbm-daemon.log"
        )
    );
    failure.path[0] = 0;
    assert_eq!(
        formatted::<256>(&failure, none),
        format!(
            "CBM daemon failed to start: bind failed with EACCES ({reason}); see the daemon log"
        )
    );
    assert_eq!(formatted::<12>(&failure, none), "CBM daemon ");
    assert_eq!(formatted::<256>(std::ptr::null(), none), "");
}

#[test]
fn malformed_failure_lines() {
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let logs = dir.path("logs");
    let folder = dir.0.join("logs");
    let path = folder.join("cbm-daemon.start-failures.log");
    // SAFETY: the endpoint owns this path until the end of the test.
    let runtime = unsafe { runtime_dir(endpoint.0) }.unwrap();
    assert!(read(&logs, runtime, 0).unwrap().is_none());
    fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
    let name = std::str::from_utf8(runtime).unwrap();
    fs::write(
        &path,
        format!(
            "v1\t100\t7\t{name}\truntime\tfirst\t13\t/a\n\n\
         v2\t200\t7\t{name}\truntime\tversion\t0\t\n\
         v1\t200\t7\t{name}\truntime\tshort\n\
         v1\t200\t7\t/other\truntime\tforeign\t0\t\n\
         v1\t150\t8\t{name}\truntime\tsecond\t0x\t/a\tb\n\
         v1\t300\t9\t{name}\truntime\tpartial\t0\t/c\0\n\
         v1\t400\t9\t{name}\truntime\tafter-nul\t0\t/d\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let f = read(&logs, runtime, 100).unwrap().unwrap();
    assert_eq!((f.recorded_at_s, f.pid, f.errno), (150, 8, 0));
    assert_eq!(text(&f.component), b"runtime");
    assert_eq!(text(&f.stage), b"second");
    assert_eq!(text(&f.path), b"/a");
    assert!(read(&logs, runtime, 151).unwrap().is_none());
    fs::hard_link(&path, folder.join("alias")).unwrap();
    assert!(read(&logs, runtime, 0).is_err());
}

#[test]
fn failure_round_trip() {
    if std::env::var_os("MORI_BOOTSTRAP_CASE").is_none() {
        assert!(
            crate::daemon_bootstrap::start_test::child(
                "failure",
                &TempDir::new()
            )
            .status()
            .unwrap()
            .success()
        );
        return;
    }
    use crate::daemon_bootstrap::cbm_daemon_ipc_endpoint_new;
    let dir = TempDir::new();
    let endpoint = Fixture::new(&dir);
    let logs = dir.path("logs");
    let other = dir.path("other");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(dir.0.join("other"))
        .unwrap();
    // SAFETY: key and parent are terminated strings, Fixture owns the new endpoint.
    let foreign = Fixture(unsafe {
        cbm_daemon_ipc_endpoint_new(c"1828000000000002".as_ptr(), other.as_ptr())
            .cast()
    });
    assert!(!foreign.0.is_null());
    let path = format!("{}.pending.tmp", endpoint.address().to_str().unwrap());
    // SAFETY: the fixture owns a live endpoint for the entire listen attempt.
    unsafe {
        crate::ipc::fail_publication(endpoint.0);
    }
    let now = wall_clock_s();
    let mut f = StartFailure::default();
    let mut ignored = StartFailure::default();
    // SAFETY: the inputs are terminated, both endpoints are live and the
    // output slots hold one complete failure each.
    unsafe {
        assert!(cbm_daemon_bootstrap_start_failure_record(
            logs.as_ptr(),
            endpoint.0,
            c"runtime".as_ptr()
        ));
        assert_eq!(
            cbm_daemon_bootstrap_start_failure_read(
                logs.as_ptr(),
                endpoint.0,
                now - 2,
                &mut f
            ),
            1
        );
        assert_eq!(
            cbm_daemon_bootstrap_start_failure_read(
                logs.as_ptr(),
                endpoint.0,
                now + 60,
                &mut ignored
            ),
            0
        );
        assert_eq!(
            cbm_daemon_bootstrap_start_failure_read(
                logs.as_ptr(),
                foreign.0,
                now - 2,
                &mut ignored
            ),
            0
        );
    }
    assert_eq!(text(&f.component), b"runtime");
    assert_eq!(text(&f.stage), b"pending_publication");
    assert_eq!(f.errno, libc::ENOSPC);
    assert_eq!(text(&f.path), path.as_bytes());
    assert_eq!(f.pid, u64::from(std::process::id()));
    let message = formatted::<512>(&f, logs.as_ptr());
    assert!(message.contains(
        "CBM daemon failed to start: pending_publication failed with ENOSPC ("
    ));
    assert!(message.contains(&path));
    assert!(message.contains("/cbm-daemon.log"));
}
