use crate::{
    ffi_output::{c_str, write},
    store_generation as generation,
    store_param::Param,
    store_rows::Text,
    store_statement_cache::Store,
};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, CString, c_char},
    ptr,
};
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn cbm_mem_strdup(class: i32, s: Text) -> Text;
    fn store_set_error(s: Store, msg: Text);
}
unsafe fn borrow(s: Store) -> Option<Connection> {
    // SAFETY: No statement or connection outlives the caller's store borrow.
    unsafe {
        let p = cbm_store_get_db(s);
        if p.is_null() {
            return None;
        }
        Connection::from_handle(p).ok()
    }
}
unsafe fn status(s: Store, result: Result<(), String>) -> i32 {
    let Err(msg) = result else { return 0 };
    let text = CString::new(msg).unwrap_or_default();
    // SAFETY: The handle copies the terminated diagnostic before return.
    unsafe { store_set_error(s, c_str(&text)) }
    -1
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_generation(
    s: Store,
    out: *mut c_char,
    n: usize,
) -> i32 {
    if out.is_null() || n == 0 {
        return -1;
    }
    // SAFETY: The output has n bytes including the terminator. An error
    // leaves an empty token so callers cannot reuse an earlier generation.
    unsafe {
        let Some(db) = borrow(s) else { return -1 };
        write(out, 0);
        status(
            s,
            generation::token(&db).and_then(|v| {
                if v.len() >= n {
                    return Err(
                        "store generation output buffer is too small".into()
                    );
                }
                ptr::copy_nonoverlapping(v.as_ptr().cast(), out, v.len());
                write(out.add(v.len()), 0);
                Ok(())
            }),
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_generation_advance(s: Store) -> i32 {
    // SAFETY: The store is live until the savepoint finishes.
    unsafe {
        let Some(db) = borrow(s) else { return -1 };
        status(s, generation::advance(&db))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_meta_get(
    s: Store,
    key: Text,
    out: *mut Text,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller provides a writable slot and releases its STORE copy.
    unsafe {
        write(out, ptr::null());
        if key.is_null() {
            return -1;
        }
        let Some(db) = borrow(s) else { return -1 };
        match generation::get(&db, Param::Text(CStr::from_ptr(key).to_bytes())) {
            Ok(Some(v)) => {
                let p = cbm_mem_strdup(10, c_str(&v));
                write(out, p);
                if p.is_null() { -1 } else { 0 }
            }
            Ok(None) => -2,
            Err(_) => -1,
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_meta_put(
    s: Store,
    key: Text,
    value: Text,
) -> i32 {
    if key.is_null() || value.is_null() {
        return -1;
    }
    // SAFETY: The store and strings are borrowed for this operation only.
    unsafe {
        let Some(db) = borrow(s) else { return -1 };
        let text = |p| Param::Text(CStr::from_ptr(p).to_bytes());
        status(s, generation::put(&db, text(key), text(value)))
    }
}
