use super::*;

fn active(version: &[u8], daemon_pid: u32) -> Status {
    Status {
        permanent: false,
        stopping: false,
        committed_clients: 0,
        daemon_pid,
        client_count: 0,
        client_pids: [0; wire::CONTROL_CLIENT_CAP],
        build_fingerprint: wire::text_field(&[b'a'; 64]).unwrap(),
        semantic_version: wire::text_field(version).unwrap(),
        muted_endpoint_holder_pid: 0,
    }
}

fn check_remedy(status: *const Status, expected: &[&str]) {
    let mut out = [0; 640];
    // SAFETY: callers pass a live status or null and the buffer has the stated size.
    assert!(unsafe {
        cbm_daemon_conflict_remedy_format(status, out.as_mut_ptr(), out.len())
    });
    // SAFETY: the formatter succeeded and terminated the output.
    let text = unsafe { std::ffi::CStr::from_ptr(out.as_ptr()) }
        .to_str()
        .unwrap();
    for part in expected {
        assert!(text.contains(part), "{part:?} missing from {text:?}");
    }
}

#[test]
fn session_managed_daemon_and_sessions() {
    let mut status = active(b"0.10.3", 4242);
    status.committed_clients = 2;
    status.client_count = 2;
    status.client_pids[..2].copy_from_slice(&[5151, 6262]);
    check_remedy(
        &status,
        &[
            "pid 4242",
            "version 0.10.3",
            "session-managed",
            "5151, 6262",
            "which -a mori",
            "mori daemon stop",
        ],
    );
}

#[test]
fn permanent_daemon_and_truncated_list() {
    let mut status = active(b"0.12.0", 77);
    status.permanent = true;
    status.committed_clients = wire::CONTROL_CLIENT_CAP as u16 + 3;
    status.client_count = wire::CONTROL_CLIENT_CAP as u8;
    status.client_pids = std::array::from_fn(|i| 1000 + i as u32);
    check_remedy(
        &status,
        &["pid 77", "permanent", "1007 and 3 more", "mori daemon stop"],
    );
}

#[test]
fn stopping_daemon() {
    let mut status = active(b"0.10.3", 99);
    status.stopping = true;
    check_remedy(&status, &["pid 99", "already stopping"]);
}

#[test]
fn missing_status() {
    check_remedy(
        std::ptr::null(),
        &["mori daemon status", "which -a mori", "mori daemon stop"],
    );
}

#[test]
fn truncated_remedy() {
    let status = active(b"0.10.3", 4242);
    let mut tiny = [1; 16];
    // SAFETY: the status is live and the destination is sized as stated or null.
    unsafe {
        assert!(!cbm_daemon_conflict_remedy_format(
            &status,
            tiny.as_mut_ptr(),
            tiny.len()
        ));
        assert_eq!(tiny[0], 0);
        assert!(!cbm_daemon_conflict_remedy_format(
            &status,
            std::ptr::null_mut(),
            0
        ));
    }
}

#[test]
fn exact_conflict_remedy() {
    let format = |status: *const Status, size: usize| {
        let mut out = [0u8; 640];
        assert!(size <= out.len());
        // SAFETY: status is null or borrowed from this test and size fits out.
        let ok = unsafe {
            cbm_daemon_conflict_remedy_format(
                status,
                out.as_mut_ptr().cast(),
                size,
            )
        };
        (
            ok,
            CStr::from_bytes_until_nul(&out)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
        )
    };
    let hint = "Usually another editor or agent session (for example Codex or Claude Code) launched a different Mori binary: close it, or point every client at one binary (compare `which -a mori` with each client's MCP config). `mori daemon stop` retires the daemon once no session uses it.";
    assert_eq!(
        format(std::ptr::null(), 640),
        (
            true,
            format!(
                "Run `mori daemon status` to see the active daemon and the sessions using it. {hint}"
            )
        )
    );
    let mut status = active(b"2.4.0", 42);
    status.build_fingerprint.fill(0);
    status.stopping = true;
    status.committed_clients = 5;
    status.client_count = 2;
    status.client_pids[..2].copy_from_slice(&[7, u32::MAX]);
    assert_eq!(
        format(&status, 640),
        (
            true,
            format!(
                "Active daemon: pid 42, version 2.4.0, session-managed, exits when its last session closes, already stopping; CBM sessions using it: pids 7, 4294967295 and 3 more. {hint}"
            )
        )
    );
    let mut status = active(b"", 42);
    status.build_fingerprint.fill(0);
    status.permanent = true;
    let (ok, text) = format(&status, 640);
    assert!(
        ok && text
            .starts_with("Active daemon: pid 42, version , permanent. Usually")
    );
    assert!(format(&status, text.len() + 1).0);
    assert_eq!(format(&status, text.len()), (false, String::new()));
}
