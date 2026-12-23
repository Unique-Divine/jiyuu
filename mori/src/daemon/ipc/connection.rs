//! Authenticated stream connections and the frames they carry.

use std::ffi::{c_int, c_void};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use super::endpoint::{Endpoint, socket_address};
use super::publication::{Listener, is_secure_socket};
use super::sys::{self, Attempt, Refused};
use super::{FRAME_HEADER_SIZE, FrameHeader, FrameKind};
use crate::ffi_output;

const SEND_TIMEOUT_MS: u32 = 5000;
const RETRY_INTERVAL_MS: u64 = 10;
/// `CBM_DAEMON_IPC_WAIT_FOREVER` in ipc.h.
const WAIT_FOREVER: u32 = u32::MAX;

/// A monotonic time in milliseconds. `u64::MAX` never comes.
#[derive(Clone, Copy)]
struct Deadline(u64);

impl Deadline {
    fn after(timeout_ms: u32) -> Self {
        Self(if timeout_ms == WAIT_FOREVER {
            u64::MAX
        } else {
            now_ms() + u64::from(timeout_ms)
        })
    }

    fn remaining_ms(self) -> u64 {
        self.0.saturating_sub(now_ms())
    }

    /// The timeout argument of poll.
    fn poll_ms(self) -> c_int {
        if self.0 == u64::MAX {
            -1
        } else {
            c_int::try_from(self.remaining_ms()).unwrap_or(c_int::MAX)
        }
    }

    /// Waits a little before a retry. False once the deadline has passed.
    fn pause(self) -> bool {
        let pause = self.remaining_ms().min(RETRY_INTERVAL_MS);
        std::thread::sleep(std::time::Duration::from_millis(pause));
        pause != 0
    }
}

fn now_ms() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the output is writable. This clock always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    now.tv_sec as u64 * 1000 + now.tv_nsec as u64 / 1_000_000
}

/// Waits until `fd` is ready for `events`. An error or hangup without them
/// is a refusal.
fn poll_until(fd: &OwnedFd, events: i16, deadline: Deadline) -> Attempt<()> {
    loop {
        let mut descriptor = libc::pollfd {
            fd: fd.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: the array has the one entry given.
        match unsafe { libc::poll(&raw mut descriptor, 1, deadline.poll_ms()) } {
            0 => return Ok(None),
            1.. if descriptor.revents & events != 0 => return Ok(Some(())),
            1.. => return Err(Refused),
            _ if sys::errno() == libc::EINTR => {}
            _ => return Err(Refused),
        }
    }
}

fn is_would_block(error: c_int) -> bool {
    error == libc::EAGAIN || error == libc::EWOULDBLOCK
}

/// Makes a socket close-on-exec, nonblocking and silent about SIGPIPE.
fn configure(fd: RawFd) -> bool {
    // SAFETY: these calls only read and change flags of the descriptor.
    unsafe {
        let descriptor = libc::fcntl(fd, libc::F_GETFD);
        let status = libc::fcntl(fd, libc::F_GETFL);
        if descriptor < 0
            || libc::fcntl(fd, libc::F_SETFD, descriptor | libc::FD_CLOEXEC) != 0
            || status < 0
            || libc::fcntl(fd, libc::F_SETFL, status | libc::O_NONBLOCK) != 0
        {
            return false;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let enabled: c_int = 1;
        // SAFETY: the option value has the length given.
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&raw const enabled).cast(),
                mem::size_of::<c_int>() as libc::socklen_t,
            ) == 0
        }
    }
    #[cfg(not(target_os = "macos"))]
    true
}

/// Adopts a new descriptor if it opened and could be configured.
fn adopt(fd: RawFd) -> Option<OwnedFd> {
    if fd < 0 {
        return None;
    }
    // SAFETY: the caller passes a descriptor just opened for it alone.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    configure(fd).then_some(owned)
}

pub(super) fn new_socket() -> Option<OwnedFd> {
    // SAFETY: socket takes no pointers.
    adopt(unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) })
}

/// Reads a fixed-size socket option.
fn socket_option<T: Copy>(fd: &OwnedFd, level: c_int, name: c_int) -> Option<T> {
    let mut value = mem::MaybeUninit::<T>::uninit();
    let mut length = mem::size_of::<T>() as libc::socklen_t;
    // SAFETY: the output has the length given. Success with an unchanged
    // length means the kernel filled the plain-data value.
    unsafe {
        (libc::getsockopt(
            fd.as_raw_fd(),
            level,
            name,
            value.as_mut_ptr().cast(),
            &raw mut length,
        ) == 0
            && length as usize == mem::size_of::<T>())
        .then(|| value.assume_init())
    }
}

/// The user and process the kernel recorded for the other end.
#[cfg(target_os = "linux")]
fn peer(fd: &OwnedFd) -> Option<(libc::uid_t, libc::pid_t)> {
    socket_option::<libc::ucred>(fd, libc::SOL_SOCKET, libc::SO_PEERCRED)
        .map(|peer| (peer.uid, peer.pid))
}

#[cfg(target_os = "macos")]
fn peer(fd: &OwnedFd) -> Option<(libc::uid_t, libc::pid_t)> {
    let (mut uid, mut gid) = (libc::uid_t::MAX, libc::gid_t::MAX);
    // SAFETY: the descriptor is live and both outputs are writable.
    if unsafe { libc::getpeereid(fd.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return None;
    }
    let pid = socket_option(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID);
    Some((uid, pid.unwrap_or(0)))
}

fn is_peer_current_user(fd: &OwnedFd) -> bool {
    peer(fd).is_some_and(|(uid, _)| uid == sys::euid())
}

/// A frame received from the peer.
pub(super) struct Frame {
    pub(super) header: FrameHeader,
    pub(super) payload: Payload,
}

/// Payload bytes from malloc, which C frees. Null for an empty frame.
pub(super) struct Payload(*mut u8);

impl Payload {
    fn new(length: usize) -> Option<Self> {
        if length == 0 {
            return Some(Self(ptr::null_mut()));
        }
        // SAFETY: malloc accepts any size.
        let bytes = unsafe { libc::malloc(length) }.cast::<u8>();
        (!bytes.is_null()).then_some(Self(bytes))
    }

    pub(super) fn into_raw(self) -> *mut u8 {
        mem::ManuallyDrop::new(self).0
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        // SAFETY: the pointer is null or a live malloc allocation.
        unsafe { libc::free(self.0.cast()) };
    }
}

/// One end of a stream whose other end belongs to this user.
///
/// A frame that stops part way poisons the connection, because the next byte
/// is no longer a frame boundary. One thread may interrupt a connection that
/// another is using. Callers serialize writers and serialize readers.
pub struct Connection {
    fd: OwnedFd,
    poisoned: AtomicBool,
}

impl Connection {
    fn new(fd: OwnedFd) -> Option<Self> {
        is_peer_current_user(&fd).then(|| Self {
            fd,
            poisoned: AtomicBool::new(false),
        })
    }

    pub(super) fn connect(endpoint: &Endpoint, timeout_ms: u32) -> Option<Self> {
        if !endpoint.is_valid() {
            return None;
        }
        let deadline = Deadline::after(timeout_ms);
        let (address, length) = socket_address(&endpoint.address)?;
        // A daemon that is starting has no socket yet, and one that is
        // stopping refuses.
        let may_retry = |error| {
            matches!(error, libc::ENOENT | libc::ECONNREFUSED)
                && deadline.pause()
        };
        loop {
            let Some(status) =
                sys::stat_at(&endpoint.directory, &endpoint.names.socket)
            else {
                if sys::errno() == libc::ENOENT && deadline.pause() {
                    continue;
                }
                return None;
            };
            if !is_secure_socket(&status) {
                return None;
            }
            let fd = new_socket()?;
            // SAFETY: the descriptor is live and the address has the length
            // given.
            let connected = unsafe {
                libc::connect(
                    fd.as_raw_fd(),
                    (&raw const address).cast(),
                    length,
                ) == 0
            };
            let mut error = if connected { 0 } else { sys::errno() };
            if error == libc::EINPROGRESS || is_would_block(error) {
                poll_until(&fd, libc::POLLOUT, deadline).ok()??;
                error = socket_option(&fd, libc::SOL_SOCKET, libc::SO_ERROR)?;
            }
            if error == 0 {
                return Self::new(fd);
            }
            drop(fd);
            if !may_retry(error) {
                return None;
            }
        }
    }

    /// Unblocks any thread using the connection. The descriptor stays open
    /// until its owner closes it.
    pub(super) fn interrupt(&self) {
        // SAFETY: the descriptor is live.
        unsafe { libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR) };
    }

    /// The peer's process ID from the kernel, or 0.
    pub(super) fn peer_pid(&self) -> u64 {
        peer(&self.fd)
            .filter(|(uid, _)| *uid == sys::euid())
            .and_then(|(_, pid)| u64::try_from(pid).ok())
            .unwrap_or(0)
    }

    fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
    }

    fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    /// Moves exactly `length` bytes, or poisons the connection.
    ///
    /// # Safety
    /// `buffer` is valid for `length` bytes, writable if `call` receives.
    unsafe fn transfer(
        &self,
        buffer: *mut u8,
        length: usize,
        events: i16,
        deadline: Deadline,
        call: unsafe fn(RawFd, *mut c_void, usize) -> isize,
    ) -> Attempt<()> {
        let mut moved = 0;
        while moved < length {
            let ready = poll_until(&self.fd, events, deadline);
            if ready != Ok(Some(())) {
                // The deadline may have cut a frame, so the stream is lost.
                self.poison();
                return ready;
            }
            // SAFETY: `moved` stays below `length`, so the rest of the buffer
            // is valid for the count given.
            let count = unsafe {
                call(
                    self.fd.as_raw_fd(),
                    buffer.add(moved).cast(),
                    length - moved,
                )
            };
            match usize::try_from(count) {
                Ok(count @ 1..) => moved += count,
                Err(_)
                    if sys::errno() == libc::EINTR
                        || is_would_block(sys::errno()) => {}
                _ => {
                    self.poison();
                    return Err(Refused);
                }
            }
        }
        Ok(Some(()))
    }

    fn write(&self, bytes: &[u8], deadline: Deadline) -> bool {
        unsafe fn send(fd: RawFd, bytes: *mut c_void, count: usize) -> isize {
            #[cfg(target_os = "macos")]
            const FLAGS: c_int = 0; // SO_NOSIGPIPE is set instead.
            #[cfg(not(target_os = "macos"))]
            const FLAGS: c_int = libc::MSG_NOSIGNAL;
            // SAFETY: the caller passes readable bytes.
            unsafe { libc::send(fd, bytes, count, FLAGS) }
        }
        let buffer = bytes.as_ptr().cast_mut();
        // SAFETY: send only reads the slice.
        let sent = unsafe {
            self.transfer(buffer, bytes.len(), libc::POLLOUT, deadline, send)
        };
        sent == Ok(Some(()))
    }

    /// Fills `length` bytes at `buffer`.
    ///
    /// # Safety
    /// `buffer` is writable for `length` bytes.
    unsafe fn read(
        &self,
        buffer: *mut u8,
        length: usize,
        deadline: Deadline,
    ) -> Attempt<()> {
        unsafe fn recv(fd: RawFd, bytes: *mut c_void, count: usize) -> isize {
            // SAFETY: the caller passes writable bytes.
            unsafe { libc::recv(fd, bytes, count, 0) }
        }
        // SAFETY: the caller's contract.
        unsafe { self.transfer(buffer, length, libc::POLLIN, deadline, recv) }
    }

    /// Sends one frame. The header and payload share one deadline.
    pub(super) fn send(
        &self,
        kind: FrameKind,
        flags: u16,
        payload: &[u8],
    ) -> bool {
        let deadline = Deadline::after(SEND_TIMEOUT_MS);
        let header = u32::try_from(payload.len()).ok().and_then(|length| {
            FrameHeader {
                kind,
                flags,
                length,
            }
            .encode()
        });
        let Some(header) = header else {
            return false;
        };
        ffi_output::bytes(&header);
        !self.is_poisoned()
            && self.write(&header, deadline)
            && (payload.is_empty()
                || !self.is_poisoned() && self.write(payload, deadline))
    }

    /// Receives one frame of at most `max_length` payload bytes. A longer one
    /// poisons the connection before its payload is allocated or read.
    ///
    /// `after_failed_send` reads an answer the peer queued before it closed.
    /// A failed send consumes no inbound bytes, so the frame boundary is
    /// intact if nothing was received yet. Sends stay disabled.
    pub(super) fn receive(
        &self,
        timeout_ms: u32,
        max_length: u32,
        after_failed_send: bool,
    ) -> Attempt<Frame> {
        let usable = || after_failed_send || !self.is_poisoned();
        if !usable() {
            return Err(Refused);
        }
        if after_failed_send {
            self.poison();
        }
        let deadline = Deadline::after(timeout_ms);
        let mut bytes = [0; FRAME_HEADER_SIZE];
        // SAFETY: the array is writable for its length.
        let read =
            unsafe { self.read(bytes.as_mut_ptr(), bytes.len(), deadline) };
        if read?.is_none() {
            return Ok(None);
        }
        let Some(header) = FrameHeader::decode(&bytes, max_length) else {
            self.poison();
            return Err(Refused);
        };
        let length = header.length as usize;
        let Some(payload) = Payload::new(length) else {
            self.poison();
            return Err(Refused);
        };
        if length != 0 {
            if !usable() {
                return Err(Refused);
            }
            // SAFETY: the allocation has `length` bytes.
            let read = unsafe { self.read(payload.0, length, deadline) };
            if read?.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(Frame { header, payload }))
    }
}

impl Listener {
    pub(super) fn accept(&self, timeout_ms: u32) -> Attempt<Connection> {
        if !self.is_own() {
            return Err(Refused);
        }
        let deadline = Deadline::after(timeout_ms);
        loop {
            if poll_until(&self.fd, libc::POLLIN, deadline)?.is_none() {
                return Ok(None);
            }
            // SAFETY: null outputs are allowed.
            let fd = unsafe {
                libc::accept(
                    self.fd.as_raw_fd(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if fd < 0
                && (sys::errno() == libc::EINTR || is_would_block(sys::errno()))
            {
                continue;
            }
            let connection =
                adopt(fd).and_then(Connection::new).ok_or(Refused)?;
            return Ok(Some(connection));
        }
    }
}

#[cfg(test)]
mod tests;
