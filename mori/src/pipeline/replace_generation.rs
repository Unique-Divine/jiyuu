//! Make way for a new generation without losing the one it replaces.
//!
//! An unreadable live database is the only evidence of what went wrong, so
//! it moves aside to "<db>.corrupt" and moves back if publication fails.

use crate::ffi_output;
use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr;

const PATH_LIMIT: usize = 4096;
const SIDECARS: [&[u8]; 2] = [b"-wal", b"-shm"];
const STORE_OK: c_int = 0;
const STORE_NOT_FOUND: c_int = -2;
const ERROR: c_int = 3;

/// Where an unreadable database went. C owns the storage.
#[repr(C)]
struct Replacement {
    quarantined: bool,
    backup_path: [c_char; PATH_LIMIT],
}

#[repr(C)]
#[derive(Default)]
struct PathInfo {
    regular: bool,
    directory: bool,
    symlink: bool,
    size: i64,
    mtime: i64,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_path_info_utf8(path: *const c_char, out: *mut PathInfo) -> c_int;
    fn cbm_rename_noreplace(from: *const c_char, to: *const c_char) -> c_int;
    fn cbm_unlink(path: *const c_char) -> c_int;
    fn cbm_replacement_remove_sidecars(
        path: *const c_char,
        error: *mut c_int,
    ) -> c_int;
    fn cbm_store_seal_existing_path_for_replace(path: *const c_char) -> c_int;
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

fn path_info(path: &CStr) -> Option<PathInfo> {
    let mut info = PathInfo::default();
    // SAFETY: the path is terminated and info is writable.
    (unsafe { cbm_path_info_utf8(path.as_ptr(), &mut info) } == 0)
        .then_some(info)
}

fn exists(path: &CStr) -> bool {
    path_info(path).is_some()
}

/// Append a suffix. The result must fit the buffer C keeps for it.
fn with_suffix(path: &CStr, suffix: &[u8]) -> Option<CString> {
    let bytes = [path.to_bytes(), suffix].concat();
    (bytes.len() < PATH_LIMIT)
        .then(|| CString::new(bytes).expect("a C path holds no interior NUL"))
}

fn rename_new(from: &CStr, to: &CStr) -> bool {
    // SAFETY: both paths are terminated.
    unsafe { cbm_rename_noreplace(from.as_ptr(), to.as_ptr()) == 0 }
}

/// Move the sidecars that exist from one database path to another.
fn move_sidecars(from: &CStr, to: &CStr) -> bool {
    SIDECARS.iter().all(|suffix| {
        let (Some(from), Some(to)) =
            (with_suffix(from, suffix), with_suffix(to, suffix))
        else {
            return false;
        };
        !exists(&from) || rename_new(&from, &to)
    })
}

/// Put a quarantined database back. A failure keeps the record of it.
fn rollback(database: &CStr, replacement: &mut Replacement) -> bool {
    if !replacement.quarantined {
        return true;
    }
    // SAFETY: quarantine wrote a terminated path.
    let backup =
        unsafe { CStr::from_ptr(replacement.backup_path.as_ptr()) }.to_owned();
    if !rename_new(&backup, database) || !move_sidecars(&backup, database) {
        return false;
    }
    replacement.quarantined = false;
    replacement.backup_path[0] = 0;
    true
}

fn quarantine(database: &CStr, replacement: &mut Replacement) -> bool {
    for attempt in 0..10_000 {
        let suffix = if attempt == 0 {
            ".corrupt".to_owned()
        } else {
            format!(".corrupt.{attempt}")
        };
        let Some(backup) = with_suffix(database, suffix.as_bytes()) else {
            return false;
        };
        let mut occupied = exists(&backup);
        for suffix in SIDECARS {
            let Some(sidecar) = with_suffix(&backup, suffix) else {
                return false;
            };
            occupied = occupied || exists(&sidecar);
        }
        if occupied {
            continue;
        }
        if !rename_new(database, &backup) {
            // Another process may have taken this name since the check.
            if exists(&backup) {
                continue;
            }
            return false;
        }
        for (out, byte) in replacement
            .backup_path
            .iter_mut()
            .zip(backup.to_bytes_with_nul())
        {
            *out = *byte as c_char;
        }
        replacement.quarantined = true;
        if move_sidecars(database, &backup) {
            return true;
        }
        rollback(database, replacement);
        return false;
    }
    false
}

/// Log a refusal. Without it the user is told to check the repository path.
fn refuse(reason: &CStr, detail: Option<(&CStr, c_int)>, database: &CStr) {
    let (key, value) = detail.unwrap_or((c"", 0));
    let value = CString::new(value.to_string()).expect("digits hold no NUL");
    // SAFETY: every logged value is terminated and both lists end in null.
    unsafe {
        if detail.is_some() {
            cbm_log(
                ERROR,
                c"finalize.prepare_failed".as_ptr(),
                c"reason".as_ptr(),
                reason.as_ptr(),
                key.as_ptr(),
                value.as_ptr(),
                c"path".as_ptr(),
                database.as_ptr(),
                ptr::null::<c_char>(),
            );
        } else {
            cbm_log(
                ERROR,
                c"finalize.prepare_failed".as_ptr(),
                c"reason".as_ptr(),
                reason.as_ptr(),
                c"path".as_ptr(),
                database.as_ptr(),
                ptr::null::<c_char>(),
            );
        }
    }
}

fn remove_sidecars(database: &CStr) -> Result<(), c_int> {
    let mut error = 0;
    // SAFETY: the path is terminated and error is writable.
    match unsafe {
        cbm_replacement_remove_sidecars(database.as_ptr(), &mut error)
    } {
        0 => Ok(()),
        _ => Err(error),
    }
}

fn prepare(
    database: &CStr,
    replacement: &mut Replacement,
    quarantine_invalid: bool,
) -> bool {
    if let Some(info) = path_info(database) {
        if !info.regular || info.symlink {
            refuse(c"destination_not_regular", None, database);
            return false;
        }
        // SAFETY: the path is terminated.
        match unsafe {
            cbm_store_seal_existing_path_for_replace(database.as_ptr())
        } {
            STORE_OK => {}
            STORE_NOT_FOUND if quarantine_invalid => {
                return quarantine(database, replacement);
            }
            // This process made the file moments ago. Quarantine would leave
            // debris that nothing collects.
            STORE_NOT_FOUND => {
                // SAFETY: the path is terminated.
                unsafe { cbm_unlink(database.as_ptr()) };
                let removed = remove_sidecars(database).is_ok();
                if !removed {
                    refuse(
                        c"invalid_destination_sidecar_cleanup",
                        None,
                        database,
                    );
                }
                return removed;
            }
            status => {
                refuse(c"seal_existing", Some((c"rc", status)), database);
                return false;
            }
        }
    }
    if let Err(error) = remove_sidecars(database) {
        refuse(c"sidecar_cleanup", Some((c"errno", error)), database);
        return false;
    }
    true
}

/// Make `database` safe to replace. The live database is quarantined when it
/// is unreadable. A private stage is removed instead.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_replacement_prepare(
    database: *const c_char,
    replacement: *mut Replacement,
    quarantine_invalid: bool,
) -> bool {
    // C may lend storage it never filled in, so clear it before a reference
    // to it exists.
    // SAFETY: C lends writable storage, and zero is valid for every field.
    let replacement = unsafe {
        replacement.write_bytes(0, 1);
        &mut *replacement
    };
    // SAFETY: C lends a terminated path.
    let database = unsafe { CStr::from_ptr(database) };
    let ready = prepare(database, replacement, quarantine_invalid);
    // SAFETY: every field of the lent struct is initialized.
    unsafe { ffi_output::written(replacement, 1) };
    ready
}

/// Put a quarantined database back after publication fails.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_replacement_rollback(
    database: *const c_char,
    replacement: &mut Replacement,
) -> bool {
    // SAFETY: C lends a terminated path.
    let restored = rollback(unsafe { CStr::from_ptr(database) }, replacement);
    // SAFETY: every field of the lent struct is initialized.
    unsafe { ffi_output::written(replacement, 1) };
    restored
}
