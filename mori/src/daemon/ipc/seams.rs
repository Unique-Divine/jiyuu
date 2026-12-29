//! Private controls for linked IPC tests.
use super::{
    diagnostics::NETWORK_CACHE_WARNED,
    publication::Stage,
    sys::{self, FileId},
};
use std::{
    cell::Cell,
    sync::atomic::{AtomicI32, Ordering},
};

thread_local! {
    pub(super) static CRASH_STAGE:Cell<i32>=const {Cell::new(0)};
    pub(super) static FILESYSTEM_MAGIC:Cell<Option<u64>>=const {Cell::new(None)};
    pub(super) static FOREIGN_OWNER:Cell<Option<(FileId,libc::uid_t)>>=const {Cell::new(None)};
    pub(super) static WSL_DRVFS:Cell<bool>=const {Cell::new(false)};
    #[cfg(target_os="linux")]
    pub(super) static OVERFLOW_READS:Cell<u32>=const {Cell::new(0)};
}

pub(super) fn publication_stage(stage: Stage) {
    if CRASH_STAGE.get() == stage as i32 {
        // SAFETY: the crash fixture must exit without running destructors.
        unsafe { libc::_exit(40 + stage as i32) };
    }
}

pub(super) fn set_filesystem(magic: u64) {
    FILESYSTEM_MAGIC.set(Some(magic));
    NETWORK_CACHE_WARNED.store(false, Ordering::SeqCst);
}

// The host may start the listener on a different thread in the child process.
static RECORD_WRITE_ERRNO: AtomicI32 = AtomicI32::new(0);

pub(crate) fn set_write_failure(errno: i32) {
    RECORD_WRITE_ERRNO.store(errno, Ordering::Release);
}

pub(super) fn record_write_fails() -> bool {
    let errno = RECORD_WRITE_ERRNO.load(Ordering::Acquire);
    if errno != 0 {
        sys::set_errno(errno);
    }
    errno != 0
}
