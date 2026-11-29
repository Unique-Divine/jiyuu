//! Append import rows in source order to the file's native table.

use std::ffi::{c_char, c_int};
use std::ptr::copy_nonoverlapping;

use crate::java_type_name::cbm_arena_strdup;
use crate::java_type_node::cbm_ffi_mark_written;
use crate::native_type_registry::{Arena, cbm_arena_alloc};

#[repr(C)]
struct ImportTable {
    arena: *mut Arena,
    names: *mut *mut *const c_char,
    targets: *mut *mut *const c_char,
    kinds: *mut *mut c_int,
    count: *mut c_int,
    capacity: *mut c_int,
}

unsafe fn copy_rows<T: Copy>(old: *const T, new: *mut T, count: usize) {
    // SAFETY: The caller lends count initialized rows and a distinct
    // allocation large enough to hold them.
    unsafe {
        copy_nonoverlapping(old, new, count);
        cbm_ffi_mark_written(new.cast(), count * size_of::<T>());
    }
}

/// # Safety
/// C lends the initialized table slots for this call. The count does not
/// exceed capacity, and the input names are live, terminated strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_append_import(
    table: &ImportTable,
    name: *const c_char,
    target: *const c_char,
    kind: c_int,
) {
    // SAFETY: The native arena owns the rows. Update the three arrays
    // together after allocation so lookup sees the same row in each.
    unsafe {
        let count = *table.count as usize;
        let capacity = *table.capacity;
        if count >= capacity as usize {
            let new_capacity = if capacity == 0 {
                16
            } else {
                let Some(doubled) = capacity.checked_mul(2) else {
                    return;
                };
                doubled
            };
            let pointer_bytes =
                new_capacity as usize * size_of::<*const c_char>();
            let kind_bytes = new_capacity as usize * size_of::<c_int>();
            let names = cbm_arena_alloc(table.arena, pointer_bytes)
                .cast::<*const c_char>();
            let targets = cbm_arena_alloc(table.arena, pointer_bytes)
                .cast::<*const c_char>();
            let kinds = cbm_arena_alloc(table.arena, kind_bytes).cast::<c_int>();
            if names.is_null() || targets.is_null() || kinds.is_null() {
                return;
            }
            if count != 0 {
                copy_rows(*table.names, names, count);
                copy_rows(*table.targets, targets, count);
                copy_rows(*table.kinds, kinds, count);
            }
            *table.names = names;
            *table.targets = targets;
            *table.kinds = kinds;
            *table.capacity = new_capacity;
        }

        let name_slot = (*table.names).add(count);
        let target_slot = (*table.targets).add(count);
        let kind_slot = (*table.kinds).add(count);
        *name_slot = cbm_arena_strdup(table.arena, name);
        *target_slot = cbm_arena_strdup(table.arena, target);
        *kind_slot = kind;
        cbm_ffi_mark_written(name_slot.cast(), size_of::<*const c_char>());
        cbm_ffi_mark_written(target_slot.cast(), size_of::<*const c_char>());
        cbm_ffi_mark_written(kind_slot.cast(), size_of::<c_int>());
        *table.count += 1;
    }
}
