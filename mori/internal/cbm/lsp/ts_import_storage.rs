//! Arena-backed import names and renamed export rows in the TypeScript resolver.

use std::ffi::{c_char, c_int};
use std::mem::size_of;
use std::ptr::null;
use std::slice;

use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::ts_type_text::ffi::mark_written;

type Row = *const c_char;

type CopyName = unsafe extern "C" fn(*mut Arena, Row) -> *mut c_char;

struct Table {
    locals: *mut Row,
    values: *mut Row,
    count: usize,
    capacity: usize,
}

impl Table {
    unsafe fn grow(&mut self, arena: *mut Arena, max_capacity: usize) -> bool {
        let capacity = if self.capacity == 0 {
            8
        } else {
            let Some(capacity) =
                self.capacity.checked_mul(2).filter(|&n| n <= max_capacity)
            else {
                return false;
            };
            capacity
        };
        let Some(bytes) = capacity.checked_mul(size_of::<Row>()) else {
            return false;
        };
        // SAFETY: The old lists are null or contain count initialized pointers, and
        // allocations in the same arena stay live after allocating the new arrays.
        unsafe {
            let locals = cbm_arena_alloc(arena, bytes).cast::<Row>();
            let values = cbm_arena_alloc(arena, bytes).cast::<Row>();
            if locals.is_null() || values.is_null() {
                return false;
            }
            for index in 0..self.count {
                let local = if self.locals.is_null() {
                    null()
                } else {
                    self.locals.add(index).read()
                };
                let value = if self.values.is_null() {
                    null()
                } else {
                    self.values.add(index).read()
                };
                locals.add(index).write(local);
                values.add(index).write(value);
            }
            mark_written(slice::from_raw_parts(locals, self.count));
            mark_written(slice::from_raw_parts(values, self.count));
            self.locals = locals;
            self.values = values;
            self.capacity = capacity;
        }
        true
    }

    unsafe fn append(&self, local: Row, value: Row) {
        // SAFETY: The caller ensures exactly one slot remains available in each array.
        unsafe {
            let local_slot = self.locals.add(self.count);
            let value_slot = self.values.add(self.count);
            local_slot.write(local);
            value_slot.write(value);
            mark_written(slice::from_raw_parts(local_slot, 1));
            mark_written(slice::from_raw_parts(value_slot, 1));
        }
    }
}

/// # Safety
/// C lends the resolver's live arena, import columns, counters, and strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_add_import(
    arena: *mut Arena,
    locals: &mut *mut Row,
    modules: &mut *mut Row,
    count: &mut c_int,
    capacity: &mut c_int,
    local: Row,
    module: Row,
    copy_name: CopyName,
    record_copies: Option<unsafe extern "C" fn(c_int)>,
) {
    let mut table = Table {
        locals: *locals,
        values: *modules,
        count: *count as usize,
        capacity: *capacity as usize,
    };
    // SAFETY: The arrays live through any growth and the strings are valid to duplicate.
    unsafe {
        if table.count == table.capacity {
            if !table.grow(arena, c_int::MAX as usize) {
                return;
            }
            if let Some(record_copies) = record_copies {
                record_copies(*count);
            }
            *locals = table.locals;
            *modules = table.values;
            *capacity = table.capacity as c_int;
        }
        let local = copy_name(arena, local);
        let module = copy_name(arena, module);
        table.append(local, module);
    }
    *count += 1;
}

/// # Safety
/// C lends the live arena, alias columns and counters, plus borrowed names.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_add_import_alias(
    arena: *mut Arena,
    locals: &mut *mut Row,
    exports: &mut *mut Row,
    count: &mut c_int,
    capacity: &mut usize,
    local: Row,
    exported: Row,
) {
    let mut table = Table {
        locals: *locals,
        values: *exports,
        count: *count as usize,
        capacity: *capacity,
    };
    // SAFETY: The initialized prefix of both arrays remains live during growth.
    unsafe {
        if table.count == table.capacity {
            if !table.grow(arena, usize::MAX) {
                return;
            }
            *locals = table.locals;
            *exports = table.values;
            *capacity = table.capacity;
        }
        table.append(local, exported);
    }
    *count += 1;
}
