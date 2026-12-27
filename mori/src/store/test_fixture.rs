use crate::store_handle_ffi as handle;
use crate::store_rows::{Node, Text};
use crate::store_statement_cache::Store;
use std::ffi::CString;
use std::path::Path;

unsafe extern "C" {
    pub fn cbm_store_upsert_project(store: Store, name: Text, root: Text)
    -> i32;
    pub fn cbm_store_upsert_node(store: Store, node: *const Node) -> i64;
    pub fn cbm_store_seal_for_atomic_publish(store: Store) -> i32;
}

pub(crate) struct TestStore(pub Store);

impl TestStore {
    fn checked(raw: Store) -> Self {
        assert!(!raw.is_null());
        Self(raw)
    }

    pub fn memory() -> Self {
        // SAFETY: The returned handle is owned by this fixture.
        Self::checked(unsafe { handle::cbm_store_open_memory() })
    }

    pub fn open(path: &Path) -> Self {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: The path lives through open.
        Self::checked(unsafe { handle::cbm_store_open_path(path.as_ptr()) })
    }

    pub fn query(path: &Path) -> Self {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: The path lives through open.
        Self::checked(unsafe {
            handle::cbm_store_open_path_query(path.as_ptr())
        })
    }

    pub fn sql<T>(&self, f: impl FnOnce(&rusqlite::Connection) -> T) -> T {
        // SAFETY: The store owns the handle throughout this temporary borrow.
        let db = unsafe {
            rusqlite::Connection::from_handle(handle::cbm_store_get_db(self.0))
        }
        .unwrap();
        f(&db)
    }
}

impl Drop for TestStore {
    fn drop(&mut self) {
        // SAFETY: This is the sole owner.
        unsafe { handle::cbm_store_close(self.0) }
    }
}
