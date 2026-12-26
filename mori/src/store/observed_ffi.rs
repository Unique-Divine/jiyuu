use super::store_observed as observed;
use rusqlite::{Connection, ffi::sqlite3};
use std::ffi::{CStr, c_char, c_void};
use std::ptr;

type Store = *mut c_void;
type Text = *const c_char;

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: Store) -> *mut sqlite3;
    fn store_set_error_sqlite(store: Store, prefix: Text);
    fn iso_now(buf: *mut c_char, len: usize);
}

fn now() -> String {
    let mut buf = [0; 64];
    // SAFETY: The store writes a terminated UTC timestamp into the supplied buffer.
    unsafe {
        iso_now(buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

unsafe fn bytes<'a>(s: Text) -> observed::Result<&'a [u8]> {
    if s.is_null() {
        return Err(None);
    }
    // SAFETY: Callers borrow terminated inputs only for the native call.
    Ok(unsafe { CStr::from_ptr(s) }.to_bytes())
}

unsafe fn db(store: Store) -> observed::Result<Connection> {
    // SAFETY: Caller lends a live store until the operation returns.
    let raw = unsafe { cbm_store_get_db(store) };
    if raw.is_null() {
        return Err(None);
    }
    // SAFETY: The temporary wrapper does not take ownership.
    unsafe { Connection::from_handle(raw) }.map_err(|_| None)
}

unsafe fn run(
    store: Store,
    op: impl FnOnce(&Connection) -> observed::Result<()>,
) -> i32 {
    // SAFETY: The wrapper and error reporter both borrow the caller's handle.
    match unsafe { db(store) }.and_then(|db| op(&db)) {
        Ok(()) => 0,
        Err(prefix) => {
            if let Some(prefix) = prefix {
                // SAFETY: Only an operation on a live store supplies a prefix.
                unsafe { store_set_error_sqlite(store, prefix.as_ptr()) };
            }
            -1
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_observed_upsert_pair(
    store: Store,
    project: Text,
    caller: Text,
    callee: Text,
    label: Text,
    count: i64,
) -> i32 {
    // SAFETY: Store and input strings are borrowed for this call.
    unsafe {
        run(store, |db| {
            observed::upsert(
                db,
                bytes(project)?,
                bytes(caller)?,
                Some(bytes(callee)?),
                bytes(label).unwrap_or_default(),
                count,
                now,
            )
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_observed_upsert_path(
    store: Store,
    project: Text,
    path: Text,
    label: Text,
    count: i64,
) -> i32 {
    // SAFETY: Store and input strings are borrowed for this call.
    unsafe {
        run(store, |db| {
            observed::upsert(
                db,
                bytes(project)?,
                bytes(path)?,
                None,
                bytes(label).unwrap_or_default(),
                count,
                now,
            )
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_observed_pair_total(
    store: Store,
    project: Text,
) -> i64 {
    // SAFETY: Store and project live until the query returns.
    unsafe {
        db(store)
            .and_then(|db| Ok(observed::total(&db, bytes(project)?)))
            .unwrap_or(-1)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_observed_evict_oldest_label(
    store: Store,
    project: Text,
    out: *mut *mut c_char,
) -> i32 {
    // SAFETY: Caller frees the returned allocation with libc free.
    unsafe {
        if !out.is_null() {
            *out = ptr::null_mut();
        }
        run(store, |db| {
            let label = observed::evict(db, bytes(project)?)?;
            if !out.is_null() {
                *out = libc::malloc(label.len() + 1).cast();
                write(*out, label.len() + 1, &label);
            }
            Ok(())
        })
    }
}

unsafe fn write(buf: *mut c_char, cap: usize, data: &[u8]) {
    if buf.is_null() || cap == 0 {
        return;
    }
    let n = data.len().min(cap - 1);
    // SAFETY: Caller supplies cap writable bytes disjoint from the source.
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr(), buf.cast(), n);
        *buf.add(n) = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_observed_lookup(
    store: Store,
    project: Text,
    caller: Text,
    callee: Text,
    count: *mut i64,
    label: *mut c_char,
    label_cap: usize,
    seen: *mut c_char,
    seen_cap: usize,
) -> i32 {
    // SAFETY: Input strings and writable outputs live through the query.
    unsafe {
        if !count.is_null() {
            *count = 0;
        }
        write(label, label_cap, &[]);
        write(seen, seen_cap, &[]);
        run(store, |db| {
            let total = observed::lookup(
                db,
                bytes(project)?,
                bytes(caller)?,
                bytes(callee)?,
                |l, s| {
                    write(label, label_cap, l);
                    write(seen, seen_cap, s);
                },
            )?;
            if !count.is_null() {
                *count = total;
            }
            Ok(())
        })
    }
}
