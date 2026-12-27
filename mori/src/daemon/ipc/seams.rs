//! Faults and observations for the C test runner. Each is inert until a test
//! sets it, and the whole file is absent from the binaries that ship.

use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::diagnostics::{NETWORK_CACHE_WARNED, set_validation};
use super::endpoint::Endpoint;
use super::locks::{LifetimeReservation, ParticipantGuard, StartupLock};
use super::private_dir::{is_single_uid_map, is_trusted_ancestor};
use super::publication::{Listener, Stage, listen};
use super::sys::{self, FileId};

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

type Hook = unsafe extern "C" fn(c_int, *mut c_void);

#[derive(Clone, Copy)]
struct InstalledHook {
    call: Hook,
    context: *mut c_void,
}

// SAFETY: the test that installs a hook keeps its context alive and callable
// from any thread until it removes the hook.
unsafe impl Send for InstalledHook {}

static PUBLICATION_HOOK: Mutex<Option<InstalledHook>> = Mutex::new(None);

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_posix_publication_hook_set_for_test(
    hook: Option<Hook>,
    context: *mut c_void,
) {
    *lock(&PUBLICATION_HOOK) = hook.map(|call| InstalledHook { call, context });
}

pub(super) fn publication_stage(stage: Stage) {
    let hook = *lock(&PUBLICATION_HOOK);
    if let Some(hook) = hook {
        // SAFETY: the installer keeps the hook and its context valid.
        unsafe { (hook.call)(stage as c_int, hook.context) };
    }
}

static RECORD_WRITE_ERRNO: AtomicI32 = AtomicI32::new(0);

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_daemon_ipc_posix_record_write_failure_set_for_test(
    errno: c_int,
) {
    RECORD_WRITE_ERRNO.store(errno, Ordering::Release);
}

/// True, with errno set, while a test makes record writes fail.
pub(super) fn record_write_fails() -> bool {
    let errno = RECORD_WRITE_ERRNO.load(Ordering::Acquire);
    if errno != 0 {
        sys::set_errno(errno);
    }
    errno != 0
}

/// # Safety
/// `detail` is null or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_set_validation_detail_for_testing(
    detail: *const c_char,
) {
    // SAFETY: the caller's contract.
    let detail = (!detail.is_null()).then(|| unsafe { CStr::from_ptr(detail) });
    set_validation(detail.unwrap_or_default().to_bytes());
}

static FILESYSTEM_MAGIC: Mutex<Option<u64>> = Mutex::new(None);

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_set_fs_magic_for_test(
    active: bool,
    magic: c_ulong,
) {
    *lock(&FILESYSTEM_MAGIC) = active.then_some(magic);
    NETWORK_CACHE_WARNED.store(false, Ordering::SeqCst);
}

pub(super) fn filesystem_magic() -> Option<u64> {
    *lock(&FILESYSTEM_MAGIC)
}

/// The outer `Option` is the override, the inner one its answer.
static OVERFLOW_UID: Mutex<Option<Option<libc::uid_t>>> = Mutex::new(None);
static OVERFLOW_READS: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_posix_set_ancestor_overflow_uid_for_test(
    active: bool,
    overflow_uid: c_ulong,
) {
    *lock(&OVERFLOW_UID) = active.then(|| tolerated(overflow_uid));
}

/// C uses (uid_t)-1 for "no overflow uid".
fn tolerated(overflow_uid: c_ulong) -> Option<libc::uid_t> {
    Some(overflow_uid as libc::uid_t).filter(|uid| *uid != libc::uid_t::MAX)
}

/// The override, or `None` after counting one real derivation.
pub(super) fn ancestor_overflow_uid() -> Option<Option<libc::uid_t>> {
    let overridden = *lock(&OVERFLOW_UID);
    if overridden.is_none() {
        OVERFLOW_READS.fetch_add(1, Ordering::Relaxed);
    }
    overridden
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_posix_overflow_compute_count_for_test() -> u32 {
    OVERFLOW_READS.load(Ordering::Relaxed)
}

/// # Safety
/// `uid_map` is null or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_posix_uid_map_is_single_uid_for_test(
    uid_map: *const c_char,
    euid: c_ulong,
) -> bool {
    if uid_map.is_null() {
        return false;
    }
    // SAFETY: the caller's contract.
    let map = unsafe { CStr::from_ptr(uid_map) };
    is_single_uid_map(map.to_bytes(), euid as libc::uid_t)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_posix_ancestor_stat_ok_for_test(
    owner: c_ulong,
    mode: u32,
    euid: c_ulong,
    overflow_active: bool,
    overflow_uid: c_ulong,
) -> bool {
    is_trusted_ancestor(
        owner as libc::uid_t,
        mode as libc::mode_t,
        euid as libc::uid_t,
        overflow_active.then(|| tolerated(overflow_uid)).flatten(),
    )
}

/// One directory reported as owned by another account, which an unprivileged
/// test cannot arrange.
static FOREIGN_OWNER: Mutex<Option<(FileId, libc::uid_t)>> = Mutex::new(None);

/// # Safety
/// `directory_path` is null or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_ipc_posix_set_foreign_owned_dir_for_test(
    directory_path: *const c_char,
    foreign_uid: c_ulong,
) -> bool {
    // SAFETY: the caller's contract.
    let path = (!directory_path.is_null())
        .then(|| unsafe { CStr::from_ptr(directory_path) });
    let owner = path
        .and_then(sys::lstat)
        .filter(|status| sys::is_kind(status, libc::S_IFDIR))
        .map(|status| (sys::file_id(&status), foreign_uid as libc::uid_t));
    *lock(&FOREIGN_OWNER) = owner;
    owner.is_some()
}

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_posix_clear_foreign_owned_dir_for_test() {
    *lock(&FOREIGN_OWNER) = None;
}

pub(super) fn foreign_owner(directory: FileId) -> Option<libc::uid_t> {
    lock(&FOREIGN_OWNER)
        .filter(|(foreign, _)| *foreign == directory)
        .map(|(_, owner)| owner)
}

static WSL_DRVFS: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_ipc_posix_force_wsl_drvfs_for_test(force: bool) {
    WSL_DRVFS.store(force, Ordering::Relaxed);
}

pub(super) fn wsl_drvfs_forced() -> bool {
    WSL_DRVFS.load(Ordering::Relaxed)
}

/// Takes every startup guard itself, then listens. Daemon hosts use
/// `cbm_daemon_ipc_listen_reserved`.
#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_daemon_ipc_listen(
    endpoint: Option<&Endpoint>,
) -> Option<Box<Listener>> {
    let endpoint = endpoint?;
    // Released last, after everything below.
    let startup = StartupLock::try_acquire(endpoint).ok()??;
    startup.clean_stale(endpoint).ok()??;
    let participant = ParticipantGuard::try_join(endpoint).ok()??;
    let mut reservation =
        Some(Box::new(LifetimeReservation::try_acquire(endpoint).ok()??));
    let mut listener = listen(Some(endpoint), &mut reservation)?;
    listener.participant = Some(participant);
    Some(Box::new(listener))
}
