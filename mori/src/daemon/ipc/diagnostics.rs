//! Reasons for this process's latest refusals. Nothing here decides policy.

use std::ffi::{CStr, CString, c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};

use super::sys::{Level, log};
use crate::ffi_output;

unsafe extern "C" {
    fn cbm_errno_name(error: c_int) -> *const c_char;
}

const VALIDATION_CAPACITY: usize = 384;
/// The longest text [`set_validation`] keeps.
pub(super) const VALIDATION_MAX: usize = VALIDATION_CAPACITY - 1;

/// C borrows this buffer, so its address never changes. The last writer wins.
static VALIDATION: [AtomicU8; VALIDATION_CAPACITY] =
    [const { AtomicU8::new(0) }; VALIDATION_CAPACITY];

/// Records why a private path was refused, cut to [`VALIDATION_MAX`] bytes.
pub(super) fn set_validation(text: &[u8]) {
    let text = &text[..text.len().min(VALIDATION_MAX)];
    for (slot, byte) in VALIDATION.iter().zip(text.iter().chain(&[0])) {
        slot.store(*byte, Ordering::Relaxed);
    }
}

pub(super) fn has_validation() -> bool {
    VALIDATION[0].load(Ordering::Relaxed) != 0
}

pub(super) fn validation() -> *const c_char {
    ffi_output::rows(&VALIDATION);
    VALIDATION.as_ptr().cast()
}

const STAGE_CAPACITY: usize = 32;
const PATH_CAPACITY: usize = 4096;

/// `cbm_daemon_ipc_listen_failure_t` in ipc.h.
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct ListenFailure {
    stage: [u8; STAGE_CAPACITY],
    errno_value: c_int,
    path: [u8; PATH_CAPACITY],
}

impl ListenFailure {
    const NONE: Self = Self {
        stage: [0; STAGE_CAPACITY],
        errno_value: 0,
        path: [0; PATH_CAPACITY],
    };
}

static LISTEN_FAILURE: Mutex<ListenFailure> = Mutex::new(ListenFailure::NONE);

pub(super) fn reset_listen_failure() {
    *LISTEN_FAILURE
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = ListenFailure::NONE;
}

/// The latest listener failure, and whether there is one.
pub(super) fn listen_failure() -> (ListenFailure, bool) {
    let failure = *LISTEN_FAILURE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    (failure, failure.stage[0] != 0)
}

/// Records and logs one listener failure. `name` is an artifact inside
/// `runtime_dir`, empty for the directory itself, or `None` when the stage
/// has no path. An `errno` of 0 means a check refused, not a system call.
pub(super) fn listen_failed(
    runtime_dir: Option<&CStr>,
    stage: &CStr,
    errno: c_int,
    name: Option<&CStr>,
) {
    let mut path = CString::default();
    if let (Some(directory), Some(name)) = (runtime_dir, name) {
        let mut bytes = directory.to_bytes().to_vec();
        if !name.is_empty() {
            bytes.push(b'/');
            bytes.extend_from_slice(name.to_bytes());
        }
        if bytes.len() < PATH_CAPACITY {
            path = CString::new(bytes).unwrap_or_default();
        }
    }
    let mut failure = ListenFailure::NONE;
    failure.errno_value = errno;
    failure.stage[..stage.count_bytes()].copy_from_slice(stage.to_bytes());
    failure.path[..path.count_bytes()].copy_from_slice(path.to_bytes());
    *LISTEN_FAILURE
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = failure;

    // SAFETY: the C table returns static strings or null.
    let errno_name = (errno != 0)
        .then(|| unsafe { cbm_errno_name(errno) })
        .filter(|name| !name.is_null())
        .map(|name| unsafe { CStr::from_ptr(name) });
    let mut fields = vec![(c"stage", stage)];
    if let Some(name) = errno_name {
        fields.push((c"errno", name));
    }
    if !path.is_empty() {
        fields.push((c"path", &path));
    }
    log(Level::Error, c"daemon.ipc.listen_failed", &fields);
}

pub(super) static NETWORK_CACHE_WARNED: AtomicBool = AtomicBool::new(false);

/// Network filesystems whose WAL shared memory SQLite cannot rely on, by
/// Linux `f_type`.
fn network_filesystem(magic: u64) -> Option<&'static CStr> {
    match magic {
        0x6969 => Some(c"NFS"),
        0xFF53_4D42 => Some(c"CIFS"),
        0xFE53_4D42 => Some(c"SMB2"),
        0x0BD0_0BD0 => Some(c"Lustre"),
        0x4750_4653 => Some(c"GPFS"),
        _ => None,
    }
}

fn filesystem_magic(path: &CStr) -> Option<u64> {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    if let Some(magic) = super::seams::filesystem_magic() {
        return Some(magic);
    }
    #[cfg(target_os = "linux")]
    return super::sys::filesystem_magic(path);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// Warns once per process that the cache is on a network filesystem. The
/// cache is still used: this is advice, not a refusal.
pub(super) fn warn_if_network_cache(cache_root: &CStr) -> bool {
    if cache_root.is_empty() {
        return false;
    }
    let Some(kind) = filesystem_magic(cache_root).and_then(network_filesystem)
    else {
        return false;
    };
    if NETWORK_CACHE_WARNED.swap(true, Ordering::SeqCst) {
        return false;
    }
    log(
        Level::Warn,
        c"daemon.cache_root_network_fs",
        &[
            (c"path", cache_root),
            (c"fs", kind),
            (c"reason", c"sqlite_wal_unreliable_on_network_fs"),
            (
                c"hint",
                c"set CBM_CACHE_DIR to local storage (docs/CONFIGURATION.md)",
            ),
        ],
    );
    true
}
