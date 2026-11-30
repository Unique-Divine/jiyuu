//! Shared ABI for the native hash table.

use std::ffi::{c_char, c_void};

#[repr(C)]
pub(super) struct HashTable {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    pub(super) fn cbm_ht_count(table: *const HashTable) -> u32;
    pub(super) fn cbm_ht_create(initial_capacity: u32) -> *mut HashTable;
    pub(super) fn cbm_ht_free(table: *mut HashTable);
    pub(super) fn cbm_ht_get(
        table: *const HashTable,
        key: *const c_char,
    ) -> *mut c_void;
    pub(super) fn cbm_ht_set(
        table: *mut HashTable,
        key: *const c_char,
        value: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn cbm_ht_delete(
        table: *mut HashTable,
        key: *const c_char,
    ) -> *mut c_void;
    pub(super) fn cbm_ht_foreach(
        table: *const HashTable,
        visit: unsafe extern "C" fn(*const c_char, *mut c_void, *mut c_void),
        context: *mut c_void,
    );
}
