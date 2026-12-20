use std::ffi::{CStr, c_int, c_void};
use std::io::{self, Read, Write};
use std::net::SocketAddr;

use socket2::{Domain, Socket, Type};

use super::readiness::{hex_encode, response_matches};

#[repr(C)]
#[derive(Clone, Copy)]
struct Readiness {
    challenge_hex: [u8; 65],
    proof_hex: [u8; 65],
}

unsafe extern "C" {
    fn cbm_now_ms() -> u64;
    fn cbm_secure_random(buffer: *mut c_void, length: usize) -> bool;
    fn cbm_secure_zero(buffer: *mut c_void, length: usize);
    fn cbm_daemon_application_client_ui_readiness_proof(
        client: *mut c_void,
        challenge: *const u8,
        proof: *mut u8,
        timeout_ms: u32,
    ) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ui_readiness_prepare(
    client: *mut c_void,
    readiness: *mut Readiness,
) -> bool {
    if client.is_null() || readiness.is_null() {
        return false;
    }
    let mut challenge = [0u8; 32];
    let mut proof = [0u8; 32];
    // SAFETY: caller provides a live client and writable readiness record.
    // The native proof API accepts exactly 32 initialized challenge bytes.
    unsafe {
        cbm_secure_zero(readiness.cast(), std::mem::size_of::<Readiness>());
        let prepared =
            cbm_secure_random(challenge.as_mut_ptr().cast(), challenge.len())
                && cbm_daemon_application_client_ui_readiness_proof(
                    client,
                    challenge.as_ptr(),
                    proof.as_mut_ptr(),
                    1000,
                ) == 1;
        if prepared {
            crate::ffi_output::write(
                readiness,
                Readiness {
                    challenge_hex: hex_encode(&challenge),
                    proof_hex: hex_encode(&proof),
                },
            );
        }
        cbm_secure_zero(challenge.as_mut_ptr().cast(), challenge.len());
        cbm_secure_zero(proof.as_mut_ptr().cast(), proof.len());
        prepared
    }
}

fn now() -> u64 {
    // SAFETY: native monotonic clock has no caller-owned state.
    unsafe { cbm_now_ms() }
}

fn remaining(deadline: u64) -> c_int {
    deadline.saturating_sub(now()).min(c_int::MAX as u64) as c_int
}

#[cfg(unix)]
fn wait(socket: &Socket, writing: bool, timeout_ms: c_int) -> bool {
    use std::os::fd::AsRawFd;
    let mut descriptor = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: if writing { libc::POLLOUT } else { libc::POLLIN },
        revents: 0,
    };
    // SAFETY: the descriptor describes one live socket, and poll updates revents.
    (unsafe { libc::poll(&mut descriptor, 1, timeout_ms) > 0 })
        && (descriptor.revents & descriptor.events) != 0
}

#[cfg(windows)]
fn wait(socket: &Socket, writing: bool, timeout_ms: c_int) -> bool {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{FD_SET, TIMEVAL, select};
    let mut ready = FD_SET::default();
    ready.fd_count = 1;
    ready.fd_array[0] = socket.as_raw_socket() as usize;
    let mut errors = ready;
    let timeout = TIMEVAL {
        tv_sec: timeout_ms / 1000,
        tv_usec: (timeout_ms % 1000) * 1000,
    };
    let (read, write) = if writing {
        (std::ptr::null_mut(), &mut ready as *mut _)
    } else {
        (&mut ready as *mut _, std::ptr::null_mut())
    };
    // SAFETY: all fd sets contain the live socket and are writable.
    (unsafe { select(0, read, write, &mut errors, &timeout) > 0 })
        && errors.fd_count == 0
}

fn would_block(error: &io::Error) -> bool {
    #[cfg(unix)]
    return error.raw_os_error().is_some_and(|code| {
        code == libc::EINPROGRESS
            || code == libc::EAGAIN
            || code == libc::EWOULDBLOCK
            || code == libc::EINTR
    });
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{
            WSAEALREADY, WSAEINPROGRESS, WSAEINTR, WSAEWOULDBLOCK,
        };
        matches!(
            error.raw_os_error(),
            Some(WSAEWOULDBLOCK | WSAEINPROGRESS | WSAEALREADY | WSAEINTR)
        )
    }
}

fn endpoint_ready(port: c_int, readiness: &Readiness, timeout_ms: u32) -> bool {
    let Ok(port) = u16::try_from(port) else {
        return false;
    };
    if port == 0 || timeout_ms == 0 {
        return false;
    }
    let Ok(socket) = Socket::new(Domain::IPV4, Type::STREAM, None) else {
        return false;
    };
    if socket.set_nonblocking(true).is_err() {
        return false;
    }
    let deadline = now().saturating_add(u64::from(timeout_ms));
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    if let Err(error) = socket.connect(&address.into()) {
        let remaining = remaining(deadline);
        if !would_block(&error)
            || remaining <= 0
            || !wait(&socket, true, remaining)
            || !matches!(socket.take_error(), Ok(None))
        {
            return false;
        }
    }
    let Ok(challenge) = CStr::from_bytes_until_nul(&readiness.challenge_hex)
    else {
        return false;
    };
    let Ok(challenge) = challenge.to_str() else {
        return false;
    };
    let request = format!(
        "GET /__cbm/ui-readiness?challenge={challenge} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/plain\r\nConnection: close\r\n\r\n"
    );
    let mut sent = 0;
    while sent < request.len() {
        let remaining = remaining(deadline);
        if remaining <= 0 || !wait(&socket, true, remaining) {
            return false;
        }
        #[cfg(target_os = "linux")]
        let result = socket
            .send_with_flags(&request.as_bytes()[sent..], libc::MSG_NOSIGNAL);
        #[cfg(not(target_os = "linux"))]
        let result = socket.send(&request.as_bytes()[sent..]);
        match result {
            Ok(0) => return false,
            Ok(count) => sent += count,
            Err(error) if would_block(&error) => {}
            Err(_) => return false,
        }
    }
    let mut response = [0u8; 4096];
    let mut received = 0;
    while received + 1 < response.len() {
        let remaining = remaining(deadline);
        if remaining <= 0 || !wait(&socket, false, remaining) {
            return false;
        }
        match (&socket).read(&mut response[received..4095]) {
            Ok(0) => break,
            Ok(count) => received += count,
            Err(error) if would_block(&error) => {}
            Err(_) => break,
        }
    }
    let Ok(proof) = readiness.proof_hex[..64].try_into() else {
        return false;
    };
    response_matches(&response[..received], proof)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_wait_for_ui(
    port: c_int,
    readiness: *const Readiness,
    timeout_ms: u32,
) -> bool {
    if readiness.is_null() {
        return false;
    }
    // SAFETY: native caller supplies a live initialized readiness record for the probe.
    let readiness = unsafe { &*readiness };
    let deadline = now().saturating_add(u64::from(timeout_ms));
    loop {
        let time = now();
        if time >= deadline {
            return false;
        }
        let attempt = (deadline - time).min(250) as u32;
        if endpoint_ready(port, readiness, attempt) {
            return true;
        }
        if now() >= deadline {
            return false;
        }
        // SAFETY: platform sleep accepts a bounded duration.
        unsafe {
            #[cfg(unix)]
            libc::usleep(50000);
            #[cfg(windows)]
            windows_sys::Win32::System::Threading::Sleep(50);
        }
    }
}

unsafe extern "C" {
    fn cbm_entry_daemon_ui_ready_timeout_ms() -> u32;
    fn cbm_entry_browser_test_marker(url: *const std::ffi::c_char) -> bool;
    fn cbm_daemon_runtime_client_close(
        client: *mut c_void,
        timeout: u32,
    ) -> bool;
    #[cfg(unix)]
    fn cbm_exec_no_shell(argv: *const *const std::ffi::c_char) -> c_int;
}

#[cfg(windows)]
#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        window: *mut c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: c_int,
    ) -> *mut c_void;
}

fn open_browser(port: c_int, err: &mut super::ffi::Stream) {
    let url = format!("http://127.0.0.1:{port}");
    let Ok(url_c) = std::ffi::CString::new(url.as_bytes()) else {
        return;
    };
    // SAFETY: native test adapter borrows this NUL-terminated ASCII URL.
    if unsafe { cbm_entry_browser_test_marker(crate::ffi_output::c_str(&url_c)) }
    {
        return;
    }
    #[cfg(unix)]
    let opened = {
        #[cfg(target_os = "macos")]
        let browser = c"open";
        #[cfg(not(target_os = "macos"))]
        let browser = c"xdg-open";
        let argv = [browser.as_ptr(), url_c.as_ptr(), std::ptr::null()];
        crate::ffi_output::rows(&argv);
        // SAFETY: native no-shell launcher borrows a NULL-terminated argv vector.
        unsafe { cbm_exec_no_shell(argv.as_ptr()) == 0 }
    };
    #[cfg(windows)]
    let opened = {
        let operation = [b'o' as u16, b'p' as u16, b'e' as u16, b'n' as u16, 0];
        let url: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
        // SAFETY: the Windows shell receives the live NUL-terminated UTF-16 URL and operation.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                url.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            ) as isize
                > 32
        }
    };
    if !opened {
        let _ = writeln!(
            err,
            "hint: could not open a browser automatically; visit {url}"
        );
    }
}

pub(super) fn finish_ui_open(
    client: &mut *mut c_void,
    port: c_int,
    browser: bool,
    out: &mut super::ffi::Stream,
    err: &mut super::ffi::Stream,
) -> c_int {
    if !browser {
        let _ = writeln!(
            out,
            "  ui: warming asynchronously on configured port {port}"
        );
        return 0;
    }
    let mut readiness = Readiness {
        challenge_hex: [0; 65],
        proof_hex: [0; 65],
    };
    // SAFETY: the caller owns the live native client and local proof record is writable.
    if !unsafe { cbm_rust_ui_readiness_prepare(*client, &mut readiness) } {
        let _ = err.write_all(b"error: the active daemon generation could not provide an authenticated UI readiness proof; browser was not opened\n");
        return 1;
    }
    // Do not hold an idle application connection while polling HTTP. The
    // already-authenticated generation proof remains valid after disconnect.
    if !client.is_null() {
        let owned = std::mem::replace(client, std::ptr::null_mut());
        // SAFETY: the caller transferred ownership of the connection for this operation.
        unsafe { cbm_daemon_runtime_client_close(owned, 5000) };
    }
    // SAFETY: native test-seam or default timeout; proof remains live for polling.
    let (ready, timeout) = unsafe {
        let timeout = cbm_entry_daemon_ui_ready_timeout_ms();
        let ready = cbm_rust_wait_for_ui(port, &readiness, timeout);
        cbm_secure_zero(
            (&mut readiness as *mut Readiness).cast(),
            std::mem::size_of::<Readiness>(),
        );
        (ready, timeout)
    };
    if !ready {
        let _ = writeln!(
            err,
            "error: UI endpoint did not become ready within {timeout} ms; browser was not opened"
        );
        let _ = writeln!(
            err,
            "hint: check the daemon log, and if port {port} is in use retry with --port=N"
        );
        return 1;
    }
    let _ = writeln!(out, "  ui: http://127.0.0.1:{port}");
    open_browser(port, err);
    0
}
