//! Activity journal entry points declared in `ui/activity.h`.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use rusqlite::{Connection, ffi};

use crate::ui_activity::{self as activity, LogFilter, Origin, TailPaths};
use crate::ui_handler::cache_path;

const MEM_CLASS_OTHER: c_int = 0;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
}

/// Borrow C text. NULL reads as empty.
///
/// # Safety
/// A non-null `text` is NUL-terminated and outlives `'a`.
unsafe fn bytes<'a>(text: *const c_char) -> &'a [u8] {
    if text.is_null() {
        return b"";
    }
    // SAFETY: the caller guarantees a live C string.
    unsafe { CStr::from_ptr(text) }.to_bytes()
}

/// Copy a reply into memory C releases with `cbm_free`. NULL without one.
fn give<E>(reply: Result<Vec<u8>, E>) -> *mut c_char {
    let Some(reply) = reply.ok().and_then(|reply| CString::new(reply).ok())
    else {
        return ptr::null_mut();
    };
    let reply = reply.as_bytes_with_nul();
    // SAFETY: cbm_alloc returns NULL or `reply.len()` writable bytes.
    unsafe {
        let out = cbm_alloc(MEM_CLASS_OTHER, reply.len()).cast::<u8>();
        if !out.is_null() {
            ptr::copy_nonoverlapping(reply.as_ptr(), out, reply.len());
        }
        out.cast()
    }
}

/// Run `body` on a handle that C keeps. `None` for a NULL handle.
///
/// # Safety
/// `db` is NULL or an open connection no other thread is using.
unsafe fn with<T>(
    db: *mut ffi::sqlite3,
    body: impl FnOnce(&Connection) -> T,
) -> Option<T> {
    if db.is_null() {
        return None;
    }
    // SAFETY: the connection is open, and this value does not own it.
    let db = unsafe { Connection::from_handle(db) }.ok()?;
    Some(body(&db))
}

/// # Safety
/// `path` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_open(
    path: *const c_char,
) -> *mut ffi::sqlite3 {
    let mut db = ptr::null_mut();
    // SAFETY: `path` is a C string. C receives the handle only when it is
    // ready; otherwise it is closed here, which accepts NULL.
    unsafe {
        let flags = activity::open_flags().bits();
        let opened = ffi::sqlite3_open_v2(path, &mut db, flags, ptr::null())
            == ffi::SQLITE_OK;
        let path = cache_path(CStr::from_ptr(path));
        let ready = opened
            && path.is_some_and(|path| {
                with(db, |db| activity::prepare(db, path).is_ok()) == Some(true)
            });
        if !ready {
            ffi::sqlite3_close(db);
            db = ptr::null_mut();
        }
    }
    db
}

/// # Safety
/// `db` is NULL or an open journal; `line` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_log(
    db: *mut ffi::sqlite3,
    line: *const c_char,
) -> bool {
    // SAFETY: the caller upholds the contract of `with` and `bytes`.
    unsafe {
        with(db, |db| {
            activity::insert(db, bytes(line), Origin::Daemon).is_ok()
        }) == Some(true)
    }
}

/// 1 for a stored record, 0 for a duplicate, -1 when it cannot be stored.
///
/// # Safety
/// `db` is NULL or an open journal; `line` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_ui_log(
    db: *mut ffi::sqlite3,
    line: *const c_char,
    historical: bool,
) -> c_int {
    let origin = if historical {
        Origin::Import
    } else {
        Origin::Frontend
    };
    // SAFETY: the caller upholds the contract of `with` and `bytes`.
    let stored =
        unsafe { with(db, |db| activity::insert(db, bytes(line), origin)) };
    match stored {
        Some(Ok(inserted)) => c_int::from(inserted),
        _ => -1,
    }
}

/// # Safety
/// `db` is NULL or an open journal; the paths are C strings, and
/// `previous_path` may be NULL.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_ui_logs(
    db: *mut ffi::sqlite3,
    limit: c_int,
    path: *const c_char,
    export_path: *const c_char,
    previous_path: *const c_char,
) -> *mut c_char {
    // SAFETY: the caller upholds the contract of `with` and `bytes`.
    unsafe {
        let paths = TailPaths {
            journal: bytes(path),
            export: bytes(export_path),
            previous: Some(bytes(previous_path)).filter(|path| !path.is_empty()),
        };
        with(db, |db| activity::ui_tail(db, limit, &paths))
            .map_or(ptr::null_mut(), give)
    }
}

/// Returns the HTTP status and stores the reply, or NULL, in `reply`.
///
/// # Safety
/// `db` is NULL or an open journal; `body` is NULL or a C string; `reply` is
/// writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_ingest(
    db: *mut ffi::sqlite3,
    body: *const c_char,
    reply: *mut *mut c_char,
) -> c_int {
    // SAFETY: the caller upholds the contract of `with` and `bytes`.
    let result = unsafe { with(db, |db| activity::ingest(db, bytes(body))) };
    let (status, json) = match result {
        Some(Ok(json)) => (200, give(Ok::<_, ()>(json))),
        Some(Err(activity::IngestError::Invalid)) => (400, ptr::null_mut()),
        _ => (503, ptr::null_mut()),
    };
    // SAFETY: the caller supplies a writable slot.
    unsafe { reply.write(json) };
    status
}

/// # Safety
/// `db` is NULL or an open journal; `project` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_agents(
    db: *mut ffi::sqlite3,
    project: *const c_char,
    after: i64,
    limit: c_int,
) -> *mut c_char {
    // SAFETY: the caller upholds the contract of `with` and `bytes`.
    unsafe {
        with(db, |db| activity::agents(db, bytes(project), after, limit))
            .map_or(ptr::null_mut(), give)
    }
}

/// # Safety
/// `db` is NULL or an open journal.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_logs(
    db: *mut ffi::sqlite3,
    after: i64,
    limit: c_int,
    min_level: c_int,
) -> *mut c_char {
    // SAFETY: NULL filters are allowed.
    unsafe {
        cbm_activity_logs_filtered(
            db,
            after,
            limit,
            min_level,
            ptr::null(),
            false,
            ptr::null(),
        )
    }
}

/// # Safety
/// `db` is NULL or an open journal; `project` is NULL or a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_logs_scoped(
    db: *mut ffi::sqlite3,
    after: i64,
    limit: c_int,
    min_level: c_int,
    project: *const c_char,
    unattributed: bool,
) -> *mut c_char {
    // SAFETY: the caller upholds the contract, and a NULL query is allowed.
    unsafe {
        cbm_activity_logs_filtered(
            db,
            after,
            limit,
            min_level,
            project,
            unattributed,
            ptr::null(),
        )
    }
}

/// # Safety
/// `db` is NULL or an open journal; `project` and `query` are NULL or C
/// strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_activity_logs_filtered(
    db: *mut ffi::sqlite3,
    after: i64,
    limit: c_int,
    min_level: c_int,
    project: *const c_char,
    unattributed: bool,
    query: *const c_char,
) -> *mut c_char {
    // SAFETY: the caller upholds the contract of `with` and `bytes`.
    unsafe {
        let filter = LogFilter {
            after,
            limit,
            min_level,
            project: (!project.is_null()).then(|| bytes(project)),
            unattributed,
            query: bytes(query),
        };
        with(db, |db| activity::logs(db, &filter)).map_or(ptr::null_mut(), give)
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "activity_ffi_httpd_test.rs"]
mod httpd;
