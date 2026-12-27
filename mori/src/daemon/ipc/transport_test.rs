use super::endpoint_test::endpoint;
use super::*;
use crate::{
    daemon_test::TempDir, ipc::native::cbm_daemon_ipc_listen as listen,
};
use std::{thread, time::Duration};

fn pair(ep: &Endpoint) -> (Box<Listener>, Connection, Connection) {
    let listener = listen(Some(ep)).unwrap();
    let client = Connection::connect(ep, 500).unwrap();
    let server = listener.accept(500).unwrap().unwrap();
    (listener, client, server)
}

fn expect_frame(conn: &Connection, kind: FrameKind, flags: u16, data: &[u8]) {
    let frame = conn
        .receive(2000, MAX_FRAME_PAYLOAD, false)
        .unwrap()
        .unwrap();
    assert_eq!(frame.header.kind, kind);
    assert_eq!(frame.header.flags, flags);
    assert_eq!(frame.header.length as usize, data.len());
    let bytes = frame.payload.into_raw();
    assert!(!bytes.is_null());
    // SAFETY: receive allocated the advertised payload with malloc.
    unsafe {
        assert_eq!(slice::from_raw_parts(bytes, data.len()), data);
        libc::free(bytes.cast());
    }
}

#[test]
fn local_roundtrip() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"1111222233334444");
    let listener = listen(Some(&ep)).unwrap();
    let pid = u64::from(std::process::id());
    thread::scope(|scope| {
        scope.spawn(|| {
            let server = listener.accept(2000).unwrap().unwrap();
            assert_eq!(server.peer_pid(), pid);
            expect_frame(&server, FrameKind::Request, 0x1234, b"\0req\xff");
            assert!(server.send(FrameKind::Response, 0xa5, b"ok\0\x7f"));
        });
        let client = Connection::connect(&ep, 2000).unwrap();
        assert_eq!(client.peer_pid(), pid);
        assert!(client.send(FrameKind::Request, 0x1234, b"\0req\xff"));
        expect_frame(&client, FrameKind::Response, 0xa5, b"ok\0\x7f");
    });
    listener.close();
}

#[test]
fn oversize_before_payload() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"2021222324252627");
    let (listener, client, server) = pair(&ep);
    assert!(client.send(FrameKind::Request, 0x2021, b"over!"));
    let mut frame = NativeFrame {
        kind: 0,
        flags: 0,
        length: 0,
    };
    let mut bytes = ptr::null_mut();
    // SAFETY: both output slots are writable for the whole call.
    let status = unsafe {
        cbm_daemon_ipc_receive_frame_bounded(
            Some(&server),
            500,
            4,
            &mut frame,
            &mut bytes,
        )
    };
    assert_eq!(status, -1);
    assert!(bytes.is_null());
    assert_eq!(frame.length, 0);
    assert!(server.receive(1, MAX_FRAME_PAYLOAD, false).is_err());
    listener.close();
}

#[test]
fn interrupt_unbounded_wait() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"1212121212121212");
    let (listener, _client, server) = pair(&ep);
    let barrier = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            assert!(server.receive(u32::MAX, MAX_FRAME_PAYLOAD, false).is_err());
        });
        barrier.wait();
        server.interrupt();
    });
    listener.close();
}

#[test]
fn delayed_listener() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"2222333344445555");
    let (start, started) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let listener = scope.spawn(|| {
            start.send(()).unwrap();
            // The 150 ms delay is the input to connect's retry path.
            thread::sleep(Duration::from_millis(150));
            listen(Some(&ep)).unwrap()
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(Connection::connect(&ep, 1500).unwrap());
        listener.join().unwrap().close();
    });
}

#[test]
fn poisoned_after_timeout() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"5a5a6b6b7c7c8d8d");
    let (listener, client, server) = pair(&ep);
    assert!(
        server
            .receive(20, MAX_FRAME_PAYLOAD, false)
            .unwrap()
            .is_none()
    );
    assert!(client.send(FrameKind::Request, 0x1357, b"after"));
    assert!(server.receive(500, MAX_FRAME_PAYLOAD, false).is_err());
    listener.close();
}

#[test]
fn partial_timeout() {
    use std::{io::Write, os::unix::net::UnixStream};
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"777788889999aaaa");
    let listener = listen(Some(&ep)).unwrap();
    let mut peer = UnixStream::connect(ep.address.to_str().unwrap()).unwrap();
    let conn = listener.accept(500).unwrap().unwrap();
    let header = |flags, length| {
        FrameHeader {
            kind: FrameKind::Request,
            flags,
            length,
        }
        .encode()
        .unwrap()
    };
    peer.write_all(&header(0, 0)[..FRAME_HEADER_SIZE / 2])
        .unwrap();
    assert!(
        conn.receive(50, MAX_FRAME_PAYLOAD, false)
            .unwrap()
            .is_none()
    );
    peer.write_all(&header(0x55aa, 3)).unwrap();
    peer.write_all(b"new").unwrap();
    assert!(conn.receive(500, MAX_FRAME_PAYLOAD, false).is_err());
    listener.close();
}

#[test]
fn raw_frames() {
    use std::{
        io::{Read, Write},
        net::Shutdown,
        os::unix::net::UnixStream,
    };
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"0a1b2c3d4e5f6076");
    let listener = listen(Some(&ep)).unwrap();
    let mut pending = None;
    // SAFETY: the listener is live and the output slot is writable.
    let status =
        unsafe { cbm_daemon_ipc_accept(Some(&listener), 0, &mut pending) };
    assert_eq!(status, 0);
    assert!(pending.is_none());
    let pair = || {
        let peer = UnixStream::connect(ep.address.to_str().unwrap()).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let server = listener.accept(1000).unwrap().unwrap();
        assert_eq!(server.peer_pid(), u64::from(std::process::id()));
        (peer, server)
    };
    for (bytes, close, result, flags, length) in [
        (
            &b"CBMD\x01\x01\x12\x34\0\0\0\x03abc"[..],
            false,
            1,
            0x1234,
            3,
        ),
        (b"CBMD\x01\x02\0\x01\0\0\0\0", false, 1, 1, 0),
        (b"CBMD\x01\x01\0\x01\0\0\0\x03abc", true, 1, 1, 3),
        (b"", true, -1, 0, 0),
        (b"", false, 0, 0, 0),
        (b"CBMD\x01", true, -1, 0, 0),
        (b"CBMD\x01", false, 0, 0, 0),
        (b"CBMD\x01\x01\0\x01\0\0\0\x03ab", true, -1, 0, 0),
        (b"CBMD\x01\x01\0\x01\0\0\0\x03ab", false, 0, 0, 0),
        (b"CBMD\x02\x01\0\x01\0\0\0\0", false, -1, 0, 0),
        (b"CBMD\x01\x03\0\x01\0\0\0\0", false, -1, 0, 0),
        (b"CBMD\x01\x01\0\x01\0\xa0\0\x01", false, -1, 0, 0),
        (b"GET / HTTP/1", false, -1, 0, 0),
    ] {
        let (mut peer, server) = pair();
        peer.write_all(bytes).unwrap();
        if close {
            peer.shutdown(Shutdown::Write).unwrap();
        }
        let mut frame = NativeFrame {
            kind: 2,
            flags: 0xffff,
            length: 0xffff,
        };
        let sentinel = ptr::from_mut(&mut frame).cast::<u8>();
        let mut payload = sentinel;
        // SAFETY: the two writable output slots are distinct. The sentinel
        // is checked before reading or freeing a returned allocation.
        unsafe {
            assert_eq!(
                cbm_daemon_ipc_receive_frame(
                    Some(&server),
                    50,
                    &mut frame,
                    &mut payload
                ),
                result
            );
            assert_eq!((frame.flags, frame.length), (flags, length));
            assert_ne!(payload, sentinel);
            assert_eq!(payload.is_null(), length == 0);
            if !payload.is_null() {
                assert_eq!(slice::from_raw_parts(payload, 3), b"abc");
                libc::free(payload.cast());
            }
        }
        assert_eq!(server.send(FrameKind::Response, 0x102, b"ok"), result == 1);
        if result == 1 {
            let mut reply = [0; 14];
            peer.read_exact(&mut reply).unwrap();
            assert_eq!(&reply, b"CBMD\x01\x02\x01\x02\0\0\0\x02ok");
        }
    }
    let (mut peer, server) = pair();
    // The ABI constructs a slice before it checks the protocol limit.
    let oversize = vec![b'x'; MAX_FRAME_PAYLOAD as usize + 1];
    // SAFETY: the first two calls reject null input. The third borrows a
    // full backing allocation for the oversized length.
    unsafe {
        assert!(!cbm_daemon_ipc_send_frame(
            Some(&server),
            1,
            0,
            ptr::null(),
            1
        ));
        assert!(!cbm_daemon_ipc_send_frame(
            Some(&server),
            3,
            0,
            ptr::null(),
            0
        ));
        assert!(!cbm_daemon_ipc_send_frame(
            Some(&server),
            1,
            0,
            oversize.as_ptr(),
            MAX_FRAME_PAYLOAD + 1
        ));
    }
    peer.write_all(b"CBMD\x01\x02\0\x01\0\0\0\x04busy").unwrap();
    drop(peer);
    assert!(!server.send(FrameKind::Request, 0, b"x"));
    let mut frame = NativeFrame::default();
    let mut payload = ptr::null_mut();
    // SAFETY: the result slots are valid and the successful receive
    // transfers ownership of the malloc buffer.
    unsafe {
        assert_eq!(
            cbm_daemon_ipc_receive_frame(
                Some(&server),
                1000,
                &mut frame,
                &mut payload
            ),
            -1
        );
        assert_eq!(
            cbm_daemon_ipc_receive_frame_after_failed_send(
                Some(&server),
                1000,
                4,
                &mut frame,
                &mut payload
            ),
            1
        );
        assert_eq!(frame.length, 4);
        assert!(!payload.is_null());
        assert_eq!(slice::from_raw_parts(payload, 4), b"busy");
        libc::free(payload.cast());
    }
    listener.close();
}
