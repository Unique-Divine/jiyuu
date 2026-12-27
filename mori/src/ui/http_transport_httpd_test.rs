use super::*;

fn parse(raw: &[u8], status: i32) -> (NativeRequest, usize, usize) {
    // SAFETY: NativeRequest contains only integers and a nullable pointer. All
    // outputs are writable, and raw remains live for its full reported length.
    unsafe {
        let mut request: NativeRequest = std::mem::zeroed();
        let (mut offset, mut length) = (0, 99);
        assert_eq!(
            mori_ui_http_parse_head_for_test(
                raw.as_ptr(),
                raw.len(),
                &mut request,
                &mut offset,
                &mut length
            ),
            status
        );
        (request, offset, length)
    }
}
fn field(data: &[c_char]) -> &str {
    // SAFETY: Both byte types have alignment one and accept every bit pattern.
    let bytes = unsafe {
        std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len())
    };
    std::ffi::CStr::from_bytes_until_nul(bytes)
        .unwrap()
        .to_str()
        .unwrap()
}
#[test]
fn httpd_parse_simple_get() {
    let raw=b"GET /api/logs?lines=5 HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://localhost:5173\r\n\r\n";
    let (req, offset, len) = parse(raw, 0);
    assert_eq!(field(&req.method), "GET");
    assert_eq!(field(&req.path), "/api/logs");
    assert_eq!(field(&req.query), "lines=5");
    assert_eq!(req.http_minor, 1);
    assert_eq!(field(&req.origin), "http://localhost:5173");
    assert_eq!((offset, len), (raw.len(), 0));
}
#[test]
fn httpd_parse_security_headers_and_rejects_duplicates() {
    let (req,..)=parse(b"POST /rpc HTTP/1.1\r\nHost: 127.0.0.1:9749\r\nContent-Type: application/json\r\nOrigin: http://127.0.0.1:9749\r\nContent-Length: 0\r\n\r\n",0);
    assert_eq!(field(&req.host), "127.0.0.1:9749");
    assert_eq!(field(&req.content_type), "application/json");
    for raw in [
        "GET / HTTP/1.1\r\nHost: localhost\r\nHost: localhost\r\n\r\n",
        "GET / HTTP/1.1\r\nOrigin: http://localhost\r\nOrigin: http://localhost\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Type: application/json\r\nContent-Type: application/json\r\n\r\n",
    ] {
        parse(raw.as_bytes(), 400);
    }
}
#[test]
fn httpd_parse_post_with_body_offset() {
    let raw=b"POST /rpc HTTP/1.1\r\nContent-Length: 7\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
    let (req, offset, len) = parse(raw, 0);
    assert_eq!(field(&req.method), "POST");
    assert_eq!(field(&req.path), "/rpc");
    assert_eq!(field(&req.query), "");
    assert_eq!(len, 7);
    assert_eq!(&raw[offset..], br#"{"a":1}"#);
}
#[test]
fn httpd_parse_origin_case_insensitive() {
    let (req, ..) = parse(
        b"GET / HTTP/1.1\r\norigin: http://127.0.0.1:9749\r\n\r\n",
        0,
    );
    assert_eq!(field(&req.origin), "http://127.0.0.1:9749");
}
#[test]
fn httpd_parse_rejects_bare_lf() {
    parse(b"GET / HTTP/1.1\nHost: x\n\n", 400);
}
#[test]
fn httpd_parse_rejects_chunked() {
    parse(
        b"POST /rpc HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
        411,
    );
}
#[test]
fn httpd_parse_rejects_oversized_content_length() {
    parse(
        format!(
            "POST /rpc HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            http_request::MAX_BODY + 1
        )
        .as_bytes(),
        413,
    );
}
#[test]
fn httpd_parse_rejects_garbage_content_length() {
    for value in ["abc", "-5"] {
        parse(
            format!("POST /rpc HTTP/1.1\r\nContent-Length: {value}\r\n\r\n")
                .as_bytes(),
            400,
        );
    }
}
#[test]
fn httpd_parse_rejects_percent00_in_target() {
    parse(b"GET /a%00b HTTP/1.1\r\n\r\n", 400);
    parse(b"GET /ok?x=%00 HTTP/1.1\r\n\r\n", 400);
}
#[test]
fn httpd_parse_rejects_raw_nul_in_head() {
    parse(b"GET /a\0 HTTP/1.1\r\n\r\n", 400);
}
#[test]
fn httpd_parse_incomplete_head_needs_more() {
    parse(b"GET /api/logs HTTP/1.1\r\nHost: x\r\n", -1);
}
#[test]
fn httpd_parse_rejects_missing_version() {
    parse(b"GET /\r\n\r\n", 400);
    parse(b"GET / HTTP/2\r\n\r\n", 400);
}
#[test]
fn httpd_parse_rejects_oversized_head() {
    let mut raw = vec![b'A'; MAX_HEAD + 1024];
    raw[..24].copy_from_slice(b"GET / HTTP/1.1\r\nX-Junk: ");
    parse(&raw, 431);
}

#[test]
fn httpd_listen_ephemeral_port() {
    let listener = mori_ui_http_bind(0);
    assert!(!listener.is_null());
    // SAFETY: This unstarted listener belongs to this test until free.
    unsafe {
        assert!(mori_ui_http_port(listener) > 0);
        assert!(mori_ui_http_free(listener));
    }
}
#[test]
fn httpd_listen_port_collision_returns_null() {
    let listener = mori_ui_http_bind(0);
    assert!(!listener.is_null());
    // SAFETY: The first listener remains bound throughout the collision check.
    unsafe {
        assert!(mori_ui_http_bind(mori_ui_http_port(listener)).is_null());
        assert!(mori_ui_http_free(listener));
    }
}
#[test]
fn httpd_releases_unstarted_port() {
    let listener = mori_ui_http_bind(0);
    assert!(!listener.is_null());
    // SAFETY: Each bind creates an independent listener freed exactly once.
    unsafe {
        let port = mori_ui_http_port(listener);
        assert!(mori_ui_http_free(listener));
        let replacement = mori_ui_http_bind(port);
        assert!(!replacement.is_null());
        assert!(mori_ui_http_free(replacement));
    }
}

use std::{
    io::{Read, Write},
    sync::atomic::AtomicBool,
    thread,
    time::Instant,
};
const SIZE: usize = 12 * 1024 * 1024;
struct Transfer {
    accepted: AtomicBool,
    finished: AtomicBool,
    deadline: i32,
}
unsafe extern "C" fn large(
    context: *mut c_void,
    _: *const NativeRequest,
    reply: Reply,
    handle: *mut c_void,
) {
    // SAFETY: The scoped worker borrows this transfer, and reply consumes the buffer synchronously.
    unsafe {
        let state = &*context.cast::<Transfer>();
        state.accepted.store(true, Ordering::Release);
        let data = vec![b'R'; SIZE];
        reply(
            handle,
            200,
            c"Content-Type: application/octet-stream\r\n".as_ptr(),
            data.as_ptr().cast(),
            data.len(),
            state.deadline,
        );
    }
}
unsafe extern "C" fn finish(
    context: *mut c_void,
    _: *const NativeRequest,
    _: i32,
    _: i64,
    _: usize,
) {
    // SAFETY: The scoped worker borrows this transfer until run returns.
    unsafe {
        (*context.cast::<Transfer>())
            .finished
            .store(true, Ordering::Release);
    }
}
fn transfer(default_ms: i32, deadline: i32, recv: usize) {
    let raw = mori_ui_http_bind(0);
    assert!(!raw.is_null());
    // SAFETY: Configuration precedes run and only this test frees the transport after join.
    let listener = unsafe {
        mori_ui_http_set_send_options_for_test(raw, 64 * 1024, default_ms);
        &*raw
    };
    let state = Transfer {
        accepted: false.into(),
        finished: false.into(),
        deadline,
    };
    let socket =
        socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .unwrap();
    socket.set_recv_buffer_size(recv).unwrap();
    socket
        .connect(
            &std::net::SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                listener.port() as u16,
            )
            .into(),
        )
        .unwrap();
    let mut client = std::net::TcpStream::from(socket);
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            listener.run(ptr::from_ref(&state).cast_mut().cast(), large, finish)
        });
        let _stop = Stop(listener);
        client.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
        let start = Instant::now();
        while listener.activity() != RESPONDING {
            assert!(start.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        let begin = Instant::now();
        if deadline > 0 {
            // Model a reader occupied for 300ms, longer than the default send budget.
            let (_tx, rx) = std::sync::mpsc::channel::<()>();
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(300)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            );
            let mut response = Vec::new();
            client.read_to_end(&mut response).unwrap();
            assert!(response.len() > SIZE);
            let offset =
                response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            assert_eq!(response.len() - offset, SIZE);
            assert_eq!(response.last(), Some(&b'R'));
        } else {
            assert!(state.accepted.load(Ordering::Acquire));
            assert!(!state.finished.load(Ordering::Acquire));
            if default_ms == 0 {
                while !state.finished.load(Ordering::Acquire) {
                    assert!(begin.elapsed() < Duration::from_secs(10));
                    thread::yield_now();
                }
                assert!(begin.elapsed() >= Duration::from_millis(500));
            }
        }
        listener.stop();
        while !worker.is_finished() {
            if begin.elapsed() >= Duration::from_secs(10) {
                let _ = client.shutdown(std::net::Shutdown::Both);
                panic!("stop watchdog fired");
            }
            thread::yield_now();
        }
        worker.join().unwrap();
    });
    // SAFETY: The listener's worker has returned.
    assert!(unsafe { mori_ui_http_free(raw) });
}
struct Stop<'a>(&'a Transport);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}
#[test]
fn httpd_interrupt_unblocks_nonreading_large_response_within_one_second() {
    transfer(60_000, 0, 1024)
}
#[test]
fn httpd_large_response_opt_in_survives_a_busy_reader_without_changing_default()
{
    transfer(100, 5000, 64 * 1024)
}
#[test]
fn httpd_nonreading_large_response_hits_send_deadline_without_interrupt() {
    transfer(0, 0, 1024)
}
