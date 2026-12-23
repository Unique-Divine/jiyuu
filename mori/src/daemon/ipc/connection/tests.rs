use std::io::{Read, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;

use super::*;

fn pair() -> (Connection, UnixStream) {
    let (ours, peer) = UnixStream::pair().unwrap();
    let fd = adopt(OwnedFd::from(ours).into_raw_fd()).unwrap();
    (Connection::new(fd).unwrap(), peer)
}

fn wire(kind: FrameKind, flags: u16, payload: &[u8]) -> Vec<u8> {
    let header = FrameHeader {
        kind,
        flags,
        length: payload.len() as u32,
    };
    [header.encode().unwrap().as_slice(), payload].concat()
}

fn body(frame: &Frame) -> &[u8] {
    if frame.payload.0.is_null() {
        return &[];
    }
    // SAFETY: the payload was received in full.
    unsafe {
        std::slice::from_raw_parts(frame.payload.0, frame.header.length as usize)
    }
}

#[test]
fn frames_keep_their_bytes_both_ways() {
    let (connection, mut peer) = pair();
    let frames = [
        wire(FrameKind::Request, 7, b"token"),
        wire(FrameKind::Request, 5, &[]),
    ]
    .concat();
    assert!(connection.send(FrameKind::Request, 7, b"token"));
    assert!(connection.send(FrameKind::Request, 5, &[]));
    let mut sent = vec![0; frames.len()];
    peer.read_exact(&mut sent).unwrap();
    assert_eq!(sent, frames);

    // The peer delivers its bytes one at a time.
    let writer = std::thread::spawn(move || {
        for byte in frames {
            peer.write_all(&[byte]).unwrap();
        }
        peer
    });
    let first = connection.receive(5000, 5, false).unwrap().unwrap();
    assert_eq!((first.header.flags, body(&first)), (7, &b"token"[..]));
    let second = connection.receive(5000, 0, false).unwrap().unwrap();
    assert_eq!((second.header.flags, second.header.length), (5, 0));
    assert!(second.payload.into_raw().is_null());
    drop(writer.join().unwrap());
}

#[test]
fn an_oversized_or_cut_frame_poisons_the_connection() {
    let (connection, mut peer) = pair();
    peer.write_all(&wire(FrameKind::Request, 6, b"body"))
        .unwrap();
    assert!(connection.receive(5000, 3, false).is_err());
    assert!(connection.is_poisoned());
    let mut unread = [0; 4];
    // SAFETY: the array is writable for its length.
    let read = unsafe {
        connection.read(unread.as_mut_ptr(), 4, Deadline::after(5000))
    };
    assert_eq!((read, &unread), (Ok(Some(())), b"body"));

    let (connection, mut peer) = pair();
    let cut = wire(FrameKind::Request, 6, b"body");
    peer.write_all(&cut[..cut.len() - 1]).unwrap();
    assert!(matches!(connection.receive(20, 4, false), Ok(None)));
    assert!(connection.is_poisoned());
}

#[test]
fn a_failed_send_can_still_read_the_queued_reply() {
    let (connection, mut peer) = pair();
    peer.write_all(&wire(FrameKind::Response, 1, b"busy"))
        .unwrap();
    drop(peer);
    assert!(!connection.send(FrameKind::Request, 1, b"hello"));
    assert!(connection.receive(5000, 4, false).is_err());
    let reply = connection.receive(5000, 4, true).unwrap().unwrap();
    assert_eq!(body(&reply), b"busy");
    assert!(!connection.send(FrameKind::Request, 5, &[]));
}
