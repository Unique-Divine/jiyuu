//! One prepared-statement cache per store. The native handle still owns
//! SQLite itself and drops this borrow before sqlite3_close_v2.
use crate::ffi_output::write;
use rusqlite::{Connection, ffi::sqlite3};
use std::ffi::c_void;
pub type Store = *mut c_void;
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn store_statement_cache(s: Store) -> *mut *mut c_void;
    fn read_batch_renew(s: Store);
}

pub unsafe fn cached<'a>(s: Store) -> Option<&'a Connection> {
    // SAFETY: Native cached statements renew a read batch before reuse.
    unsafe {
        let db = connection(s)?;
        read_batch_renew(s);
        Some(db)
    }
}

// Plan probes and uncached reads must not move the snapshot boundary.
pub unsafe fn connection<'a>(s: Store) -> Option<&'a Connection> {
    // SAFETY: Each store is used by one caller at a time. The cache slot
    // starts null and stays valid until close. No statement escapes this call.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return None;
        }
        let slot = store_statement_cache(s);
        if (*slot).is_null() {
            let conn = Connection::from_handle(db).ok()?;
            conn.set_prepared_statement_cache_capacity(32);
            write(slot, Box::into_raw(Box::new(conn)).cast());
        }
        (*slot).cast::<Connection>().as_ref()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn store_drop_statement_cache(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: Store close returns the unique allocation created above once.
        unsafe { drop(Box::from_raw(p.cast::<Connection>())) }
    }
}
