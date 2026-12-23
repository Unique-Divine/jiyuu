//! The daemon service functions C calls.

use std::{
    ffi::{CStr, CString, OsStr, c_char, c_int, c_void},
    fs::{File, OpenOptions},
    mem::ManuallyDrop,
    os::{
        fd::FromRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    ptr,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use super::{
    Conflict, PROTOCOL_VERSION, Peer, Reason, conflict_log, read_exactly,
};
use crate::ffi_output;

const VERSION_CAP: usize = 64;
const FINGERPRINT_CAP: usize = 65;
const KEY_CAP: usize = 17;
const PATH_CAP: usize = 4096;
const LOG_CAP: usize = 1024 * 1024;
const LOG_NAME: &CStr = c"daemon-conflicts.ndjson";

const INVALID: c_int = 0;
const COMPATIBLE: c_int = 1;

#[unsafe(no_mangle)]
static CBM_DAEMON_PROTOCOL_VERSION: u32 = PROTOCOL_VERSION;

/// `cbm_daemon_build_identity_t`.
#[repr(C)]
struct Identity {
    version: *const c_char,
    build: *const c_char,
    cache: *const c_char,
    protocol: u32,
}

/// `cbm_daemon_conflict_t`.
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeConflict {
    status: c_int,
    active_version: [u8; VERSION_CAP],
    active_build: [u8; FINGERPRINT_CAP],
    requested_version: [u8; VERSION_CAP],
    requested_build: [u8; FINGERPRINT_CAP],
    active_cache: [u8; FINGERPRINT_CAP],
    requested_cache: [u8; FINGERPRINT_CAP],
    active_protocol: u32,
    requested_protocol: u32,
}

/// `cbm_sha256_ctx`. The C hash uses the CPU's SHA instructions, and every
/// process hashes its own image at startup.
#[repr(C)]
struct Sha256 {
    state: [u32; 8],
    bits: u64,
    buffer: [u8; 64],
    used: usize,
    schedule: [u32; 64],
}

unsafe extern "C" {
    fn cbm_sha256_init(context: *mut Sha256);
    fn cbm_sha256_update(context: *mut Sha256, data: *const c_void, len: usize);
    fn cbm_sha256_final(context: *mut Sha256, out: *mut u8);
    fn cbm_resolve_cache_dir() -> *const c_char;
    fn cbm_daemon_ipc_private_log_open(
        directory: *const c_char,
        base_name: *const c_char,
        cap_bytes: usize,
    ) -> *mut libc::FILE;
}

/// The text before the first NUL, or `None` without one.
fn text(bytes: &[u8]) -> Option<&str> {
    CStr::from_bytes_until_nul(bytes).ok()?.to_str().ok()
}

/// Borrows a C string shorter than `cap`, or `None`.
///
/// # Safety
/// A non-null `value` is readable up to its NUL or `cap` bytes, for `'a`.
unsafe fn bounded<'a>(value: *const c_char, cap: usize) -> Option<&'a [u8]> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the caller vouches for `cap` bytes or a NUL before them.
    let length = unsafe { libc::strnlen(value, cap) };
    // SAFETY: strnlen just read those bytes.
    (length < cap)
        .then(|| unsafe { std::slice::from_raw_parts(value.cast(), length) })
}

impl Identity {
    /// # Safety
    /// Each non-null string is valid for the borrow of `self`.
    unsafe fn peer(&self) -> Option<Peer<'_>> {
        // SAFETY: the caller vouches for the strings.
        let field = |value, cap| unsafe {
            std::str::from_utf8(bounded(value, cap)?).ok()
        };
        let peer = Peer {
            version: field(self.version, VERSION_CAP)?,
            build: field(self.build, FINGERPRINT_CAP)?,
            cache: if self.cache.is_null() {
                ""
            } else {
                field(self.cache, FINGERPRINT_CAP)?
            },
            protocol: self.protocol,
        };
        (peer.valid() && peer.protocol != 0).then_some(peer)
    }
}

impl NativeConflict {
    fn new(status: c_int, active: &Peer, requested: &Peer) -> Self {
        fn field<const N: usize>(value: &str) -> [u8; N] {
            let mut out = [0; N];
            // `Peer::valid` keeps every text shorter than its field.
            out[..value.len()].copy_from_slice(value.as_bytes());
            out
        }
        Self {
            status,
            active_version: field(active.version),
            active_build: field(active.build),
            requested_version: field(requested.version),
            requested_build: field(requested.build),
            active_cache: field(active.cache),
            requested_cache: field(requested.cache),
            active_protocol: active.protocol,
            requested_protocol: requested.protocol,
        }
    }

    fn get(&self) -> Option<Conflict<'_>> {
        Some(Conflict {
            reason: Reason::from_status(self.status)?,
            active: Peer {
                version: text(&self.active_version)?,
                build: text(&self.active_build)?,
                cache: text(&self.active_cache)?,
                protocol: self.active_protocol,
            },
            requested: Peer {
                version: text(&self.requested_version)?,
                build: text(&self.requested_build)?,
                cache: text(&self.requested_cache)?,
                protocol: self.requested_protocol,
            },
        })
    }
}

/// Copies `value` and a NUL to C, or nothing when it does not fit.
///
/// # Safety
/// `out` is writable for `cap` bytes.
unsafe fn put(out: *mut c_char, cap: usize, value: &str) -> bool {
    let Ok(value) = CString::new(value) else {
        return false;
    };
    let bytes = value.as_bytes_with_nul();
    if bytes.len() > cap {
        return false;
    }
    // SAFETY: the caller supplies `cap` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr().cast(), out, bytes.len());
        ffi_output::written(out, bytes.len());
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_rendezvous_key(out: *mut c_char) -> bool {
    // SAFETY: a non-null `out` holds KEY_CAP bytes.
    !out.is_null()
        && unsafe {
            put(out, KEY_CAP, &format!("{:016x}", super::rendezvous_key()))
        }
}

fn file_fingerprint(file: &File) -> Option<String> {
    let before = file.metadata().ok()?;
    if !before.is_file() {
        return None;
    }
    let mut context = Sha256 {
        state: [0; 8],
        bits: 0,
        buffer: [0; 64],
        used: 0,
        schedule: [0; 64],
    };
    // SAFETY: the context has the C layout, and init sets it up.
    unsafe { cbm_sha256_init(&mut context) };
    let complete = read_exactly(file, before.size(), |bytes| {
        ffi_output::bytes(bytes);
        // SAFETY: the context is initialized and the bytes are live.
        unsafe {
            cbm_sha256_update(&mut context, bytes.as_ptr().cast(), bytes.len())
        };
    });
    let after = file.metadata().ok()?;
    let identity =
        |status: &std::fs::Metadata| (status.dev(), status.ino(), status.size());
    if !complete || identity(&before) != identity(&after) {
        return None;
    }
    let mut digest = [0u8; 32];
    // SAFETY: the context is initialized and the digest holds 32 bytes.
    unsafe { cbm_sha256_final(&mut context, digest.as_mut_ptr()) };
    Some(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Writes the fingerprint, or an empty string when there is none.
///
/// # Safety
/// A non-null `out` is writable for FINGERPRINT_CAP bytes.
unsafe fn put_fingerprint(out: *mut c_char, value: Option<String>) -> bool {
    // SAFETY: the caller supplies the buffer.
    !out.is_null()
        && unsafe {
            put(out, FINGERPRINT_CAP, value.as_deref().unwrap_or_default())
        }
        && value.is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_build_fingerprint_native_file(
    native_file: usize,
    out: *mut c_char,
) -> bool {
    let fingerprint = c_int::try_from(native_file).ok().and_then(|fd| {
        // SAFETY: C keeps the descriptor open for the call and closes it
        // itself, so the wrapper must not.
        let file = ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
        file_fingerprint(&file)
    });
    // SAFETY: C supplies FINGERPRINT_CAP bytes or NULL.
    unsafe { put_fingerprint(out, fingerprint) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_build_fingerprint_file(
    path: *const c_char,
    out: *mut c_char,
) -> bool {
    // SAFETY: C passes a string or NULL.
    let fingerprint = unsafe { bounded(path, PATH_CAP) }.and_then(|path| {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(OsStr::from_bytes(path))
            .ok()?;
        file_fingerprint(&file)
    });
    // SAFETY: C supplies FINGERPRINT_CAP bytes or NULL.
    unsafe { put_fingerprint(out, fingerprint) }
}

/// Decides whether two sides can work together. The daemon does not know a
/// client's cache, so only the client's own check compares caches.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_hello_compare(
    active: *const Identity,
    requested: *const Identity,
    conflict_out: *mut NativeConflict,
) -> c_int {
    if conflict_out.is_null() {
        return INVALID;
    }
    let empty = Peer::default();
    // SAFETY: C passes live identities or NULL.
    let peers = unsafe {
        active
            .as_ref()
            .and_then(|identity| identity.peer())
            .zip(requested.as_ref().and_then(|identity| identity.peer()))
    };
    let (status, active, requested) = match peers {
        None => (INVALID, empty, empty),
        Some((active, requested)) => {
            let status = if active.protocol != requested.protocol {
                Reason::Protocol as c_int
            } else if !active.cache.is_empty()
                && !requested.cache.is_empty()
                && active.cache != requested.cache
            {
                Reason::CacheRoot as c_int
            } else {
                COMPATIBLE
            };
            (status, active, requested)
        }
    };
    let conflict = NativeConflict::new(status, &active, &requested);
    // SAFETY: the out pointer is non-null and writable.
    unsafe { ffi_output::write(conflict_out, conflict) };
    status
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_conflict_format(
    conflict: *const NativeConflict,
    out: *mut c_char,
    out_size: usize,
) -> bool {
    if out.is_null() || out_size == 0 {
        return false;
    }
    // SAFETY: C passes a live conflict or NULL.
    let message = unsafe { conflict.as_ref() }
        .and_then(NativeConflict::get)
        .and_then(|conflict| conflict.message());
    // SAFETY: C supplies `out_size` writable bytes.
    unsafe {
        put(out, out_size, "");
        message.is_some_and(|message| put(out, out_size, &message))
    }
}

type Hook = unsafe extern "C" fn(*mut c_void, c_int);

/// The context as an address, so the static is `Sync`.
static TEST_HOOK: Mutex<Option<(Hook, usize)>> = Mutex::new(None);

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_conflict_log_set_test_hook(
    hook: Option<Hook>,
    context: *mut c_void,
) {
    if let Ok(mut slot) = TEST_HOOK.lock() {
        *slot = hook.map(|hook| (hook, context as usize));
    }
}

/// # Safety
/// `path` is a live C string or NULL.
unsafe fn append(
    path: *const c_char,
    conflict: &NativeConflict,
    cap: usize,
) -> Option<()> {
    if path.is_null() || cap == 0 {
        return None;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let record = conflict.get()?.record(now.as_secs() as i64)?;
    // SAFETY: the caller vouches for the string.
    let path = unsafe { CStr::from_ptr(path) };
    conflict_log::append(path, record.as_bytes(), cap, |stage| {
        let hook = TEST_HOOK.lock().ok().and_then(|slot| *slot);
        if let Some((hook, context)) = hook {
            // SAFETY: the test keeps the context alive while the hook is set.
            unsafe { hook(context as *mut c_void, stage as c_int) };
        }
    })
    .ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_conflict_log_append(
    log_path: *const c_char,
    conflict: *const NativeConflict,
    cap_bytes: usize,
) -> bool {
    // SAFETY: C passes a live conflict and path, or NULL.
    unsafe {
        conflict
            .as_ref()
            .and_then(|conflict| append(log_path, conflict, cap_bytes))
            .is_some()
    }
}

/// Records a refusal in this client's own cache.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_conflict_log(
    conflict: *const NativeConflict,
) -> bool {
    // SAFETY: C passes a live conflict or NULL, and the resolver returns
    // NULL or a string that outlives the call.
    let (conflict, cache) = unsafe {
        let cache = cbm_resolve_cache_dir();
        if cache.is_null() {
            return false;
        }
        (conflict.as_ref(), CStr::from_ptr(cache).to_bytes())
    };
    let Some(conflict) = conflict else {
        return false;
    };
    let logs = [cache, b"/logs"].concat();
    let path = [&logs, b"/".as_slice(), LOG_NAME.to_bytes()].concat();
    if cache.is_empty() || path.len() >= PATH_CAP {
        return false;
    }
    let (Ok(logs), Ok(path)) = (CString::new(logs), CString::new(path)) else {
        return false;
    };
    // SAFETY: every string is live, and the stream is closed exactly once.
    unsafe {
        // Creates the owner-only directory and log when they are missing.
        let seed = cbm_daemon_ipc_private_log_open(
            logs.as_ptr(),
            LOG_NAME.as_ptr(),
            LOG_CAP,
        );
        !seed.is_null()
            && libc::fclose(seed) == 0
            && append(path.as_ptr(), conflict, LOG_CAP).is_some()
    }
}
