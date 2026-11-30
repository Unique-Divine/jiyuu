//! Allocate the native tables and global namespace for a C# index.

use super::super::scope::{files::File, namespaces::Namespace};
use crate::native_type_registry::Arena;
use crate::{
    ffi_output,
    native_hash_table::{HashTable, cbm_ht_create},
};
use std::ffi::{c_int, c_void};

const MEMORY_OTHER: c_int = 0;
const CAPACITIES: [u32; 10] =
    [1024, 4096, 4096, 64, 64, 256, 256, 256, 256, 256];
const NAMESPACE_CAPACITY: c_int = 256;
const NONE: c_int = -1;

unsafe extern "C" {
    fn cbm_arena_init(arena: *mut Arena);
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_calloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_msb_new() -> *mut c_void;
}

#[repr(C)]
struct Tables {
    index: *mut c_void,
    arena: *mut Arena,
    hashes: [*mut *mut HashTable; CAPACITIES.len()],
    stats: *mut *mut c_void,
    stats_bytes: usize,
    model: *mut *mut c_void,
    files: *mut *mut File,
    file_count: c_int,
    run_to_file: *mut *mut c_int,
    run_count: c_int,
    namespaces: *mut *mut Namespace,
    namespace_count: *mut c_int,
    namespace_capacity: *mut c_int,
    allocate_zeroed: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
}

impl Tables {
    fn initialize(&self) -> bool {
        // SAFETY: These are the empty writable fields of the native index.
        unsafe { cbm_arena_init(self.arena) };
        let mut tables_ready = true;
        for (slot, capacity) in self.hashes.iter().zip(CAPACITIES) {
            let table = unsafe { cbm_ht_create(capacity) };
            unsafe { ffi_output::write(*slot, table) };
            tables_ready &= !table.is_null();
        }

        let stats = unsafe { cbm_calloc(MEMORY_OTHER, self.stats_bytes) };
        let model = unsafe { cbm_msb_new() };
        let files = unsafe {
            (self.allocate_zeroed)(
                self.index,
                self.file_count as usize * size_of::<File>(),
            )
        }
        .cast();
        let run_to_file = unsafe {
            cbm_alloc(
                MEMORY_OTHER,
                (self.run_count as usize + 1) * size_of::<c_int>(),
            )
        }
        .cast();
        unsafe {
            ffi_output::write(self.stats, stats);
            ffi_output::write(self.model, model);
            ffi_output::write(self.files, files);
            ffi_output::write(self.run_to_file, run_to_file);
        }
        if !tables_ready
            || stats.is_null()
            || model.is_null()
            || files.is_null()
            || run_to_file.is_null()
        {
            return false;
        }
        for id in 0..self.run_count as usize {
            unsafe { ffi_output::write(run_to_file.add(id), NONE) };
        }

        let namespaces = unsafe {
            (self.allocate_zeroed)(
                self.index,
                NAMESPACE_CAPACITY as usize * size_of::<Namespace>(),
            )
        }
        .cast();
        unsafe { ffi_output::write(self.namespaces, namespaces) };
        if namespaces.is_null() {
            return false;
        }
        unsafe {
            ffi_output::write(self.namespace_count, 1);
            ffi_output::write(self.namespace_capacity, NAMESPACE_CAPACITY);
            namespaces.write(Namespace::root());
            ffi_output::written(namespaces, 1);
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_init_tables(input: *const Tables) -> bool {
    // SAFETY: The native vtable provides the complete initial index fields.
    unsafe { &*input }.initialize()
}
