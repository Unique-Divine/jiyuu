//! Thin wrappers over the Unix calls the transport makes.

use std::ffi::{CStr, c_char, c_int};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};

use crate::ffi_output;

unsafe extern "C" {
    fn cbm_log(level: c_int, event: *const c_char, ...);
    fn cbm_macos_extended_acl_fd_is_empty(fd: c_int) -> bool;
    fn cbm_macos_extended_acl_fd_is_deny_only(fd: c_int) -> bool;
    fn cbm_macos_extended_acl_fd_clear(fd: c_int) -> bool;
}

/// A state that is unsafe, foreign or failed on I/O. C sees it as -1.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refused;

/// What a nonblocking step produced. C sees 1, 0 (busy, absent or timed out)
/// or -1.
pub(super) type Attempt<T> = Result<Option<T>, Refused>;

pub(super) fn code<T>(attempt: &Attempt<T>) -> c_int {
    match attempt {
        Ok(Some(_)) => 1,
        Ok(None) => 0,
        Err(Refused) => -1,
    }
}

/// `Some(())` for true, so a check can become an [`Attempt`].
pub(super) fn when(condition: bool) -> Option<()> {
    condition.then_some(())
}

pub(super) fn errno() -> c_int {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub(super) fn set_errno(value: c_int) {
    #[cfg(target_os = "macos")]
    // SAFETY: the returned address is this thread's errno.
    unsafe {
        *libc::__error() = value;
    }
    #[cfg(not(target_os = "macos"))]
    // SAFETY: the returned address is this thread's errno.
    unsafe {
        *libc::__errno_location() = value;
    }
}

/// Lets a later [`errno`] tell a failed call from a refused predicate.
pub(super) fn clear_errno() {
    set_errno(0);
}

pub(super) fn retry_interrupted(mut call: impl FnMut() -> c_int) -> bool {
    loop {
        if call() == 0 {
            return true;
        }
        if errno() != libc::EINTR {
            return false;
        }
    }
}

pub(super) fn euid() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

pub(super) fn pid() -> libc::pid_t {
    // SAFETY: getpid takes no arguments and cannot fail.
    unsafe { libc::getpid() }
}

/// The file a descriptor or path names, whatever its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileId {
    pub(super) device: libc::dev_t,
    pub(super) inode: libc::ino_t,
}

pub(super) fn file_id(status: &libc::stat) -> FileId {
    FileId {
        device: status.st_dev,
        inode: status.st_ino,
    }
}

pub(super) fn is_kind(status: &libc::stat, kind: libc::mode_t) -> bool {
    status.st_mode & libc::S_IFMT == kind
}

pub(super) fn mode_bits(status: &libc::stat) -> libc::mode_t {
    status.st_mode & 0o7777
}

fn stat_with(call: impl FnOnce(*mut libc::stat) -> c_int) -> Option<libc::stat> {
    let mut status = MaybeUninit::uninit();
    // SAFETY: a zero return means the kernel filled the whole structure.
    (call(status.as_mut_ptr()) == 0).then(|| unsafe { status.assume_init() })
}

pub(super) fn fstat(fd: &OwnedFd) -> Option<libc::stat> {
    // SAFETY: the descriptor is live and the output is writable.
    stat_with(|out| unsafe { libc::fstat(fd.as_raw_fd(), out) })
}

pub(super) fn lstat(path: &CStr) -> Option<libc::stat> {
    // SAFETY: the path is NUL-terminated and the output is writable.
    stat_with(|out| unsafe { libc::lstat(path.as_ptr(), out) })
}

/// Stats a directory entry itself, never a symlink's target.
pub(super) fn stat_at(directory: &OwnedFd, name: &CStr) -> Option<libc::stat> {
    // SAFETY: the descriptor is live, the name is NUL-terminated and the
    // output is writable.
    stat_with(|out| unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            out,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })
}

/// The magic number of the filesystem that `call` asks about. `f_type` has a
/// different width on each ABI, but every magic is 32-bit.
#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_cast)]
fn magic_with(call: impl FnOnce(*mut libc::statfs) -> c_int) -> Option<u64> {
    let mut status = MaybeUninit::uninit();
    // SAFETY: a zero return means the kernel filled the whole structure.
    (call(status.as_mut_ptr()) == 0)
        .then(|| unsafe { status.assume_init() }.f_type as u64 & 0xFFFF_FFFF)
}

#[cfg(target_os = "linux")]
pub(super) fn filesystem_magic(path: &CStr) -> Option<u64> {
    // SAFETY: the path is NUL-terminated and the output is writable.
    magic_with(|out| unsafe { libc::statfs(path.as_ptr(), out) })
}

#[cfg(target_os = "linux")]
pub(super) fn filesystem_magic_of(fd: &OwnedFd) -> Option<u64> {
    // SAFETY: the descriptor is live and the output is writable.
    magic_with(|out| unsafe { libc::fstatfs(fd.as_raw_fd(), out) })
}

fn adopt(fd: RawFd) -> Option<OwnedFd> {
    // SAFETY: the caller passes the result of a call that opened a descriptor
    // for it alone.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn open(path: &CStr, flags: c_int) -> Option<OwnedFd> {
    // SAFETY: the path is NUL-terminated and no flag here creates a file.
    adopt(unsafe { libc::open(path.as_ptr(), flags | libc::O_CLOEXEC) })
}

/// Opens an entry of `directory`. A created file is private to its owner.
pub(super) fn open_at(
    directory: &OwnedFd,
    name: &CStr,
    flags: c_int,
) -> Option<OwnedFd> {
    let private: libc::c_uint = 0o600;
    // SAFETY: the descriptor is live and the name is NUL-terminated.
    adopt(unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            private,
        )
    })
}

pub(super) fn duplicate(fd: &OwnedFd) -> Option<OwnedFd> {
    // SAFETY: the descriptor is live.
    adopt(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })
}

/// Closes `fd` and reports whether the kernel did.
pub(super) fn close(fd: OwnedFd) -> bool {
    // SAFETY: ownership of the descriptor passes to close.
    unsafe { libc::close(fd.into_raw_fd()) == 0 }
}

pub(super) fn chmod(fd: &OwnedFd, mode: libc::mode_t) -> bool {
    // SAFETY: the descriptor is live.
    unsafe { libc::fchmod(fd.as_raw_fd(), mode) == 0 }
}

pub(super) fn make_directory(parent: &OwnedFd, name: &CStr) -> bool {
    // SAFETY: the descriptor is live and the name is NUL-terminated.
    unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) == 0 }
}

pub(super) fn unlink(directory: &OwnedFd, name: &CStr) -> bool {
    // SAFETY: the descriptor is live and the name is NUL-terminated.
    unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) == 0 }
}

/// Hard-links `source` to `target` in one directory, never overwriting.
///
/// Without AT_SYMLINK_FOLLOW, linkat links the source entry itself. macOS 14
/// headers offer AT_SYMLINK_NOFOLLOW_ANY, but its kernel rejects that flag
/// here with EINVAL.
pub(super) fn link(directory: &OwnedFd, source: &CStr, target: &CStr) -> bool {
    let fd = directory.as_raw_fd();
    // SAFETY: the descriptor is live and both names are NUL-terminated.
    unsafe { libc::linkat(fd, source.as_ptr(), fd, target.as_ptr(), 0) == 0 }
}

pub(super) fn sync_file(fd: &OwnedFd) -> bool {
    // SAFETY: the descriptor is live.
    unsafe { libc::fsync(fd.as_raw_fd()) == 0 }
}

/// Makes the directory's entries durable where the filesystem can. Some,
/// including Darwin's, have no directory sync. Record contents are synced
/// before publication, and recovery accepts either order after a crash.
pub(super) fn sync_directory(fd: &OwnedFd) -> bool {
    // SAFETY: the descriptor is live.
    retry_interrupted(|| unsafe { libc::fsync(fd.as_raw_fd()) }) || {
        let error = errno();
        error == libc::EINVAL
            || error == libc::ENOTSUP
            || error == libc::EOPNOTSUPP
    }
}

/// Sets both file times to now.
pub(super) fn refresh_times(fd: &OwnedFd) -> bool {
    // SAFETY: the descriptor is live and null times mean the current time.
    unsafe { libc::futimens(fd.as_raw_fd(), std::ptr::null()) == 0 }
}

pub(super) fn acl_is_empty(fd: &OwnedFd) -> bool {
    // SAFETY: the descriptor is live.
    unsafe { cbm_macos_extended_acl_fd_is_empty(fd.as_raw_fd()) }
}

pub(super) fn acl_is_deny_only(fd: &OwnedFd) -> bool {
    // SAFETY: the descriptor is live.
    unsafe { cbm_macos_extended_acl_fd_is_deny_only(fd.as_raw_fd()) }
}

pub(super) fn acl_clear(fd: &OwnedFd) -> bool {
    // SAFETY: the descriptor is live.
    unsafe { cbm_macos_extended_acl_fd_clear(fd.as_raw_fd()) }
}

#[derive(Clone, Copy)]
#[repr(i32)]
pub(super) enum Level {
    Warn = 2,
    Error = 3,
}

/// Logs one event with up to four key-value fields.
pub(super) fn log(level: Level, event: &CStr, fields: &[(&CStr, &CStr)]) {
    debug_assert!(fields.len() <= 4);
    // The logger stops at the first null key.
    let field = |index: usize| match fields.get(index) {
        Some((key, value)) => (ffi_output::c_str(key), ffi_output::c_str(value)),
        None => (std::ptr::null(), std::ptr::null()),
    };
    let [a, b, c, d] = [0, 1, 2, 3].map(field);
    // SAFETY: every pointer is a live C string or null, and a null key ends
    // the list.
    unsafe {
        cbm_log(
            level as c_int,
            ffi_output::c_str(event),
            a.0,
            a.1,
            b.0,
            b.1,
            c.0,
            c.1,
            d.0,
            d.1,
            std::ptr::null::<c_char>(),
        );
    }
}
