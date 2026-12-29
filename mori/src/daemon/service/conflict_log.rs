//! The owner-only log of refused clients. `<log>.lock` serializes the check,
//! the rotation and the append across daemon processes.

use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::{FileExt, MetadataExt},
    },
};

const PATH_CAP: usize = 4096;
/// Leaves room for the longest suffix, ".lock".
const NAME_MAX: usize = 255 - 5;

fn check(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

fn os(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn retry(mut call: impl FnMut() -> libc::c_int) -> io::Result<()> {
    loop {
        match os(call()) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result.map(drop),
        }
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

struct Directory(OwnedFd);

impl Directory {
    /// Opens the log's parent, which only this account may write.
    fn open(path: &CStr) -> io::Result<Self> {
        let flags = libc::O_RDONLY
            | libc::O_DIRECTORY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW;
        // SAFETY: the path is a live C string.
        let fd = os(unsafe { libc::open(path.as_ptr(), flags) })?;
        // SAFETY: open returned a new descriptor.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let status = file.metadata()?;
        check(status.uid() == euid() && status.mode() & 0o022 == 0)?;
        Ok(Self(file.into()))
    }

    fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// Opens or creates one private regular file, and says whether it is new.
    fn private_file(
        &self,
        name: &CStr,
        flags: libc::c_int,
    ) -> io::Result<(File, bool)> {
        let flags = flags
            | libc::O_RDWR
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK;
        let open = |flags| -> io::Result<File> {
            // SAFETY: the directory and the name are live for the call.
            let fd = os(unsafe {
                libc::openat(
                    self.raw(),
                    name.as_ptr(),
                    flags,
                    0o600 as libc::c_uint,
                )
            })?;
            // SAFETY: openat returned a new descriptor.
            Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
        };
        let (file, created) = match open(flags | libc::O_CREAT | libc::O_EXCL) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                (open(flags)?, false)
            }
            result => (result?, true),
        };
        self.verify(name, &file)?;
        // SAFETY: the descriptor is open.
        os(unsafe { libc::fchmod(file.as_raw_fd(), 0o600) })?;
        Ok((file, created))
    }

    /// The name must still lead to this file, and nothing else may.
    fn verify(&self, name: &CStr, file: &File) -> io::Result<()> {
        let held = file.metadata()?;
        check(held.is_file() && held.uid() == euid() && held.nlink() == 1)?;
        let mut named = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstatat fills the buffer when it succeeds.
        let named = unsafe {
            os(libc::fstatat(
                self.raw(),
                name.as_ptr(),
                named.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            ))?;
            named.assume_init()
        };
        // The field types differ between platforms.
        #[allow(clippy::unnecessary_cast)]
        check(
            named.st_mode & libc::S_IFMT == libc::S_IFREG
                && named.st_dev as u64 == held.dev()
                && named.st_ino as u64 == held.ino(),
        )
    }
}

fn suffixed(name: &CStr, suffix: &str) -> io::Result<CString> {
    let mut bytes = name.to_bytes().to_vec();
    bytes.extend_from_slice(suffix.as_bytes());
    Ok(CString::new(bytes)?)
}

/// Splits a path the way `dirname` and `basename` do.
fn split(path: &CStr) -> io::Result<(CString, CString)> {
    let path = path.to_bytes();
    check(!path.is_empty() && path.len() < PATH_CAP)?;
    let (parent, name) = match path.iter().rposition(|&byte| byte == b'/') {
        Some(0) => (&b"/"[..], &path[1..]),
        Some(slash) => (&path[..slash], &path[slash + 1..]),
        None => (&b"."[..], path),
    };
    check(
        !name.is_empty()
            && name.len() <= NAME_MAX
            && name != b"."
            && name != b"..",
    )?;
    Ok((CString::new(parent)?, CString::new(name)?))
}

/// Where a test may pause an append.
#[derive(Clone, Copy)]
pub(super) enum Stage {
    BeforeLock = 1,
    AfterLock = 2,
}

/// Appends one complete record, or leaves the log as it was. A record that
/// would cross `cap` first moves the log to `<log>.1`.
pub(super) fn append(
    path: &CStr,
    record: &[u8],
    cap: usize,
    pause: impl Fn(Stage),
) -> io::Result<()> {
    let (parent, name) = split(path)?;
    let directory = Directory::open(&parent)?;
    let (lock, lock_created) =
        directory.private_file(&suffixed(&name, ".lock")?, 0)?;
    pause(Stage::BeforeLock);
    // Closing the file releases the lock, on every path out.
    // SAFETY: the descriptor stays open for each call.
    retry(|| unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) })?;
    pause(Stage::AfterLock);

    let (mut log, created) = directory.private_file(&name, libc::O_APPEND)?;
    let mut directory_changed = lock_created || created;
    let mut size = log.metadata()?.len();
    let cap = cap as u64;
    if size > 0 && (size > cap || record.len() as u64 > cap.saturating_sub(size))
    {
        // SAFETY: both names and the directory are live for the call.
        os(unsafe {
            libc::renameat(
                directory.raw(),
                name.as_ptr(),
                directory.raw(),
                suffixed(&name, ".1")?.as_ptr(),
            )
        })?;
        (log, _) = directory.private_file(&name, libc::O_APPEND)?;
        size = log.metadata()?.len();
        directory_changed = true;
    }
    if size > 0 {
        let mut last = [0];
        log.read_exact_at(&mut last, size - 1)?;
        check(last == *b"\n")?;
    }
    if let Err(error) = log
        .write_all(record)
        // SAFETY: the descriptor stays open for each call.
        .and_then(|()| retry(|| unsafe { libc::fsync(log.as_raw_fd()) }))
    {
        let _ = log.set_len(size);
        return Err(error);
    }
    if directory_changed {
        // SAFETY: the descriptor stays open for each call.
        retry(|| unsafe { libc::fsync(directory.raw()) })?;
    }
    Ok(())
}
