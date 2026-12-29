//! The progress callback can run inside any SQLite step. It only touches
//! the cancellation token and latched status, never the connection.
use crate::{
    ffi_output::{c_str, write},
    store_rows::Text,
    store_scope::{self as scope, CANCELLED, DISCARD, ERROR},
    store_statement_cache::Store,
};
use rusqlite::{Connection, ffi::*};
use std::{cell::Cell, ptr::null_mut};
type Cancel = unsafe extern "C" fn(Store) -> bool;
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn store_progress_owner(s: Store) -> Store;
    fn store_progress_acquire(
        s: Store,
        p: Store,
        interval: i32,
        cb: unsafe extern "C" fn(Store) -> i32,
        ctx: Store,
    ) -> bool;
    fn store_progress_release(s: Store, p: Store) -> bool;
    fn cbm_store_exec(s: Store, sql: Text) -> i32;
}
struct Scope {
    store: Store,
    db: Connection,
    cancel: Option<Cancel>,
    context: Store,
    status: Cell<i32>,
    timeout: Cell<Option<i32>>,
    query_only: Cell<Option<i32>>,
    transaction: Cell<bool>,
    owned: Cell<bool>,
}
impl Scope {
    fn fail(&self, status: i32) -> i32 {
        if self.status.get() == 0 {
            self.status.set(if status == CANCELLED {
                CANCELLED
            } else {
                ERROR
            })
        }
        self.status.get()
    }
    fn poll(&self) -> i32 {
        // SAFETY: The cancellation context is retained until the scope closes.
        if self.status.get() == 0
            && self.cancel.is_some_and(|f| unsafe { f(self.context) })
        {
            self.fail(CANCELLED);
        }
        self.status.get()
    }
    fn token(&self) -> Store {
        std::ptr::from_ref(self).cast_mut().cast()
    }
    fn check(&self) -> i32 {
        if self.poll() != 0 {
            return self.status.get();
        }
        // SAFETY: A live scope retains its store and registration identity.
        if !self.transaction.get()
            || unsafe { store_progress_owner(self.store) } != self.token()
            || self.db.is_autocommit()
        {
            return self.fail(ERROR);
        }
        0
    }
    fn open(&self) -> bool {
        // SAFETY: The boxed scope stays at one address until cleanup unregisters
        // the callback. All SQL uses the same borrowed connection.
        unsafe {
            if self.poll() != 0
                || !store_progress_acquire(
                    self.store,
                    self.token(),
                    1000,
                    progress,
                    self.token(),
                )
            {
                return false;
            }
            self.owned.set(true);
            let Some(timeout) = scope::pragma(&self.db, "PRAGMA busy_timeout;")
                .filter(|n| *n >= 0)
            else {
                return false;
            };
            self.timeout.set(Some(timeout));
            if sqlite3_busy_timeout(self.db.handle(), 0) != SQLITE_OK
                || self.poll() != 0
            {
                return false;
            }
            let Some(q) = scope::pragma(&self.db, "PRAGMA query_only;")
                .filter(|v| matches!(v, 0 | 1))
            else {
                return false;
            };
            self.query_only.set(Some(q));
            if cbm_store_exec(self.store, c_str(c"PRAGMA query_only=ON;")) != 0
                || scope::pragma(&self.db, "PRAGMA query_only;") != Some(1)
                || self.poll() != 0
            {
                return false;
            }
            let rc = cbm_store_exec(self.store, c_str(c"BEGIN DEFERRED;"));
            self.transaction.set(!self.db.is_autocommit());
            rc == 0
                && self.transaction.get()
                && self.poll() == 0
                && scope::pin(&self.db)
                && self.check() == 0
        }
    }
    fn cleanup(&self) -> i32 {
        // SAFETY: The caller still owns the store. Restore every changed setting
        // even when an earlier restoration has already failed.
        unsafe {
            let mut clean = !self.owned.get()
                || store_progress_release(self.store, self.token());
            if self.transaction.get() {
                if self.db.is_autocommit() {
                    self.fail(ERROR);
                } else {
                    clean &= cbm_store_exec(self.store, c_str(c"ROLLBACK;"))
                        == 0
                        && self.db.is_autocommit();
                }
            }
            if let Some(q) = self.query_only.get() {
                let sql = if q == 1 {
                    c"PRAGMA query_only=ON;"
                } else {
                    c"PRAGMA query_only=OFF;"
                };
                clean &= cbm_store_exec(self.store, c_str(sql)) == 0
                    && scope::pragma(&self.db, "PRAGMA query_only;") == Some(q);
            }
            if let Some(t) = self.timeout.get() {
                clean &= sqlite3_busy_timeout(self.db.handle(), t) == SQLITE_OK
                    && scope::pragma(&self.db, "PRAGMA busy_timeout;")
                        == Some(t);
            }
            if clean { self.status.get() } else { DISCARD }
        }
    }
}
unsafe extern "C" fn progress(p: Store) -> i32 {
    // SAFETY: Only open registers this callback and cleanup unregisters it.
    i32::from(unsafe { &*p.cast::<Scope>() }.poll() != 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_read_scope_open(
    store: Store,
    cancel: Option<Cancel>,
    context: Store,
    out: *mut *mut Scope,
) -> i32 {
    if out.is_null() {
        return ERROR;
    }
    // SAFETY: The writable output receives one scope or null. No current
    // statement may be active when the scope takes over this connection.
    unsafe {
        write(out, null_mut());
        let raw = cbm_store_get_db(store);
        if raw.is_null()
            || !store_progress_owner(store).is_null()
            || sqlite3_get_autocommit(raw) == 0
        {
            return ERROR;
        }
        let mut stmt = sqlite3_next_stmt(raw, null_mut());
        while !stmt.is_null() {
            if sqlite3_stmt_busy(stmt) != 0 {
                return ERROR;
            }
            stmt = sqlite3_next_stmt(raw, stmt);
        }
        let Ok(db) = Connection::from_handle(raw) else {
            return ERROR;
        };
        let p = Box::new(Scope {
            store,
            db,
            cancel,
            context,
            status: Cell::new(0),
            timeout: Cell::new(None),
            query_only: Cell::new(None),
            transaction: Cell::new(false),
            owned: Cell::new(false),
        });
        if !p.open() {
            p.fail(ERROR);
            return p.cleanup();
        }
        write(out, Box::into_raw(p));
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_read_scope_check(p: *const Scope) -> i32 {
    // SAFETY: Non-null input is a live scope from open.
    unsafe { p.as_ref() }.map_or(ERROR, Scope::check)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_read_scope_fail(
    p: *const Scope,
    status: i32,
) -> i32 {
    // SAFETY: Non-null input is a live scope from open.
    unsafe { p.as_ref() }.map_or(ERROR, |scope| scope.fail(status))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_read_scope_store(p: *const Scope) -> Store {
    // SAFETY: Non-null input is a live scope from open.
    unsafe { p.as_ref() }.map_or(null_mut(), |scope| scope.store)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_read_scope_close(p: *mut Scope) -> i32 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: Close consumes the unique pointer returned from open.
    unsafe { Box::from_raw(p) }.cleanup()
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "scope_test.rs"]
mod store_scope;
