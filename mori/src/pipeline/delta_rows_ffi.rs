//! C entry points of [`crate::delta_rows`]. Failures are -1, as in C.

use crate::delta_rows::{self as rows, SavedEdge};
use crate::go_value_files::files;
use rusqlite::{Connection, ffi::sqlite3};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

pub(crate) const FAILED: c_int = -1;

pub(crate) type Store = *mut c_void;

unsafe extern "C" {
    fn cbm_store_get_db(store: Store) -> *mut sqlite3;
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

/// `cbm_delta_saved_edge_t`. Rust allocates and frees all four strings.
#[repr(C)]
pub(crate) struct CSavedEdge {
    pub(crate) source_qn: *mut c_char,
    pub(crate) target_qn: *mut c_char,
    pub(crate) kind: *mut c_char,
    pub(crate) props: *mut c_char,
}

/// The store's connection, which stays open when this wrapper is dropped.
///
/// # Safety
/// `store` is null or live, and stays live while the wrapper is used.
pub(crate) unsafe fn connection(store: Store) -> Option<Connection> {
    // SAFETY: the caller upholds it.
    unsafe {
        let db = cbm_store_get_db(store);
        (!db.is_null()).then(|| Connection::from_handle(db).ok())?
    }
}

/// # Safety
/// `text` is null or a terminated string that outlives the result.
pub(crate) unsafe fn bytes<'a>(text: *const c_char) -> &'a [u8] {
    if text.is_null() {
        return b"";
    }
    // SAFETY: the caller upholds it.
    unsafe { CStr::from_ptr(text) }.to_bytes()
}

/// # Safety
/// `paths` points to `count` terminated strings that outlive the result.
pub(crate) unsafe fn list<'a>(
    paths: *const *const c_char,
    count: usize,
) -> Vec<&'a [u8]> {
    // SAFETY: the caller upholds it.
    (0..count)
        .map(|i| unsafe { bytes(*paths.add(i)) })
        .collect()
}

pub(crate) fn owned(mut text: Vec<u8>) -> *mut c_char {
    // C ends a string at its first zero byte.
    text.truncate(text.iter().position(|&b| b == 0).unwrap_or(text.len()));
    CString::new(text).unwrap_or_default().into_raw()
}

fn count(result: rusqlite::Result<usize>) -> c_int {
    result.map_or(FAILED, |n| c_int::try_from(n).unwrap_or(c_int::MAX))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_snapshot_inbound(
    store: Store,
    project: *const c_char,
    paths: *const *const c_char,
    path_count: c_int,
    out: &mut *mut CSavedEdge,
    out_count: &mut c_int,
) -> c_int {
    (*out, *out_count) = (null_mut(), 0);
    let Some(len) = usize::try_from(path_count).ok().filter(|&n| n > 0) else {
        return 0;
    };
    // SAFETY: C lends the store and all strings for this call.
    let saved = unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        rows::snapshot_inbound(&db, bytes(project), &list(paths, len))
    };
    let Ok(saved) = saved else { return FAILED };
    let Ok(len) = c_int::try_from(saved.len()) else {
        return FAILED;
    };
    if len > 0 {
        let edges: Box<[_]> = saved
            .into_iter()
            .map(
                |SavedEdge {
                     source,
                     target,
                     kind,
                     props,
                 }| CSavedEdge {
                    source_qn: owned(source),
                    target_qn: owned(target),
                    kind: owned(kind),
                    props: owned(props),
                },
            )
            .collect();
        (*out, *out_count) = (Box::into_raw(edges).cast(), len);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_free_snapshot(
    items: *mut CSavedEdge,
    count: c_int,
) {
    if items.is_null() {
        return;
    }
    let len = usize::try_from(count).unwrap_or_default();
    // SAFETY: C returns the slice and count of cbm_delta_snapshot_inbound.
    unsafe {
        let items =
            Box::from_raw(std::ptr::slice_from_raw_parts_mut(items, len));
        for edge in &items {
            for text in [edge.source_qn, edge.target_qn, edge.kind, edge.props] {
                drop(CString::from_raw(text));
            }
        }
    }
}

fn log(message: &CStr, fields: [(&CStr, usize); 2]) {
    const INFO: c_int = 1;
    let [(first, a), (second, b)] = fields;
    let text = |n: usize| CString::new(n.to_string()).unwrap_or_default();
    // SAFETY: every string is terminated and lives through the call. A null
    // key ends the list.
    unsafe {
        cbm_log(
            INFO,
            message.as_ptr(),
            first.as_ptr(),
            text(a).as_ptr(),
            if second.is_empty() {
                null()
            } else {
                second.as_ptr()
            },
            text(b).as_ptr(),
            null::<c_char>(),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_purge(
    store: Store,
    project: *const c_char,
    paths: *const *const c_char,
    path_count: c_int,
) -> c_int {
    let Some(len) = usize::try_from(path_count).ok().filter(|&n| n > 0) else {
        return 0;
    };
    let total = [(c"files_total", len), (c"", 0)];
    // SAFETY: C lends the store and all strings for this call.
    let purged = unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        log(c"delta.purge.start", total);
        rows::purge(&db, bytes(project), &list(paths, len), |done| {
            log(
                c"delta.purge.progress",
                [(c"files_done", done), (c"files_total", len)],
            );
        })
    };
    if purged.is_err() {
        return FAILED;
    }
    log(c"delta.purge.done", total);
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_drop_edgeless(
    store: Store,
    project: *const c_char,
    label: *const c_char,
) -> c_int {
    // SAFETY: C lends the store and both strings for this call.
    unsafe {
        connection(store).map_or(FAILED, |db| {
            count(rows::drop_edgeless(&db, bytes(project), bytes(label)))
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_drop_unreferenced(
    store: Store,
    project: *const c_char,
    label: *const c_char,
    edge_types: *const *const c_char,
) -> c_int {
    if edge_types.is_null() {
        return FAILED;
    }
    // SAFETY: C lends the store, the strings and the null-terminated list.
    unsafe {
        let len = (0..)
            .take_while(|&i| !(*edge_types.add(i)).is_null())
            .count();
        connection(store).map_or(FAILED, |db| {
            count(rows::drop_unreferenced(
                &db,
                bytes(project),
                bytes(label),
                &list(edge_types, len),
            ))
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_drop_edges_from_label(
    store: Store,
    project: *const c_char,
    kind: *const c_char,
    label: *const c_char,
) -> c_int {
    // SAFETY: C lends the store and all strings for this call.
    unsafe {
        connection(store).map_or(FAILED, |db| {
            count(rows::drop_edges_from_label(
                &db,
                bytes(project),
                bytes(kind),
                bytes(label),
            ))
        })
    }
}

/// Give every file to `add`. `method` is the qualified name. Returns whether
/// the index could be read.
///
/// # Safety
/// The store is live, both strings are terminated, and `add` takes `context`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_go_value_files(
    store: Store,
    project: *const c_char,
    method: *const c_char,
    add: unsafe extern "C" fn(*mut c_void, *const c_char),
    context: *mut c_void,
) -> bool {
    // SAFETY: the caller upholds it.
    let found = unsafe {
        connection(store)
            .and_then(|db| files(&db, bytes(project), bytes(method)).ok())
    };
    let Some(found) = found else { return false };
    for path in found {
        // SAFETY: `owned` makes a string that this call takes back.
        unsafe {
            let path = CString::from_raw(owned(path));
            add(context, path.as_ptr());
        }
    }
    true
}
