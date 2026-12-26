//! Own the connection's progress handler while the MCP reader fills a page.
use crate::file_outline::{OutlineRow, mori_read_file_outline};
use rusqlite::ffi::{sqlite3, sqlite3_free};
use std::ffi::{c_char, c_void};
use std::{ptr, slice};

type Handle = *mut c_void;
type Text = *const c_char;
type Cancel = Option<unsafe extern "C" fn(Handle) -> bool>;

#[repr(C)]
struct Row {
    name: Text,
    label: Text,
    qualified_name: Text,
    start_line: i32,
    end_line: i32,
}
const _: () = assert!(size_of::<Row>() == size_of::<OutlineRow>());

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: Handle) -> *mut sqlite3;
    fn store_progress_acquire(
        store: Handle,
        owner: Handle,
        interval: i32,
        callback: unsafe extern "C" fn(Handle) -> i32,
        context: Handle,
    ) -> bool;
    fn store_progress_release(store: Handle, owner: Handle) -> bool;
}

struct Guard {
    cancel: Cancel,
    context: Handle,
}
unsafe extern "C" fn cancelled(p: Handle) -> bool {
    // SAFETY: The guard and borrowed callback context live until release.
    unsafe {
        let guard = &*p.cast::<Guard>();
        guard.cancel.is_some_and(|f| f(guard.context))
    }
}
unsafe extern "C" fn progress(p: Handle) -> i32 {
    // SAFETY: SQLite receives the same guard as the page reader.
    i32::from(unsafe { cancelled(p) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_free_file_outline(
    rows: *mut OutlineRow,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The reader returns count initialized rows in SQLite storage.
    unsafe {
        for row in
            slice::from_raw_parts(rows.cast::<Row>(), count.max(0) as usize)
        {
            for p in [row.name, row.label, row.qualified_name] {
                sqlite3_free(p.cast_mut().cast());
            }
        }
        sqlite3_free(rows.cast());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_get_file_outline(
    store: Handle,
    project: Text,
    file: Text,
    labels: *const Text,
    n: i32,
    limit: i32,
    offset: i32,
    cancel: Cancel,
    context: Handle,
    out: *mut *mut OutlineRow,
    count: *mut i32,
    total: *mut i32,
) -> i32 {
    // SAFETY: The caller lends writable outputs and terminated strings, including n labels.
    unsafe {
        if !out.is_null() {
            *out = ptr::null_mut();
        }
        if !count.is_null() {
            *count = 0;
        }
        if !total.is_null() {
            *total = 0;
        }
        let db = cbm_store_get_db(store);
        if db.is_null()
            || project.is_null()
            || *project == 0
            || file.is_null()
            || *file == 0
            || out.is_null()
            || count.is_null()
            || total.is_null()
            || !(0..=16).contains(&n)
            || (n > 0 && labels.is_null())
            || !(1..=200).contains(&limit)
            || offset < 0
        {
            return -1;
        }
        for i in 0..n as usize {
            let label = *labels.add(i);
            if label.is_null() || *label == 0 {
                return -1;
            }
        }
        let mut guard = Guard { cancel, context };
        let p = ptr::from_mut(&mut guard).cast();
        if cancelled(p) {
            return -3;
        }
        // Even a null callback must respect an existing progress handler.
        if !store_progress_acquire(store, p, 1000, progress, p) {
            return -1;
        }
        let mut status = mori_read_file_outline(
            db,
            project,
            file,
            labels,
            n,
            limit,
            offset,
            256 * 1024,
            cancelled,
            p,
            out,
            count,
            total,
        );
        if cancelled(p) {
            status = -3;
        }
        store_progress_release(store, p);
        if status != 0 {
            cbm_store_free_file_outline(*out, *count);
            *out = ptr::null_mut();
            *count = 0;
            *total = 0;
        }
        status
    }
}
