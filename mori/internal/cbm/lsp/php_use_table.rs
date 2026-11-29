//! Store PHP import aliases in the file's ordered native use table.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::php_resolver::native::PhpContext;

pub(crate) const CLASS: c_int = 0;
pub(crate) const FUNCTION: c_int = 1;
pub(crate) const CONSTANT: c_int = 2;

type Names = *mut *const c_char;

#[repr(C)]
struct UseTable {
    arena: *mut Arena,
    names: Names,
    targets: Names,
    kinds: *mut c_int,
    count: c_int,
    capacity: c_int,
}

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, text: *const c_char) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_use_table(ctx: *const PhpContext) -> UseTable;
    fn cbm_php_write_use_table(ctx: *mut PhpContext, table: &UseTable);
    fn cbm_php_first_use_index(
        ctx: *mut PhpContext,
        name: *const c_char,
    ) -> c_int;
    fn cbm_php_next_use_index(
        ctx: *const PhpContext,
        name: *const c_char,
        index: c_int,
    ) -> c_int;
}

impl UseTable {
    fn grow(&mut self) -> bool {
        let Some(capacity) = self
            .capacity
            .checked_mul(2)
            .map(|capacity| capacity.max(16))
        else {
            return false;
        };
        let names_size = capacity as usize * size_of::<*const c_char>();
        let kinds_size = capacity as usize * size_of::<c_int>();
        let names = unsafe { cbm_arena_alloc(self.arena, names_size) }
            .cast::<*const c_char>();
        let targets = unsafe { cbm_arena_alloc(self.arena, names_size) }
            .cast::<*const c_char>();
        let kinds =
            unsafe { cbm_arena_alloc(self.arena, kinds_size) }.cast::<c_int>();
        if names.is_null() || targets.is_null() || kinds.is_null() {
            return false;
        }
        if self.count != 0 {
            let count = self.count as usize;
            unsafe {
                ptr::copy_nonoverlapping(self.names, names, count);
                ptr::copy_nonoverlapping(self.targets, targets, count);
                ptr::copy_nonoverlapping(self.kinds, kinds, count);
            }
        }
        self.names = names;
        self.targets = targets;
        self.kinds = kinds;
        self.capacity = capacity;
        true
    }

    fn append(
        &mut self,
        local: *const c_char,
        target: *const c_char,
        kind: c_int,
    ) -> bool {
        let grow = self.count >= self.capacity;
        if grow && !self.grow() {
            return false;
        }
        let index = self.count as usize;
        unsafe {
            self.names
                .add(index)
                .write(cbm_arena_strdup(self.arena, local));
            self.targets
                .add(index)
                .write(cbm_arena_strdup(self.arena, target));
            self.kinds.add(index).write(kind);
        }
        self.count += 1;
        let start = if grow { 0 } else { index };
        let count = self.count as usize - start;
        unsafe {
            cbm_ffi_mark_written(
                self.names.add(start).cast(),
                count * size_of::<*const c_char>(),
            );
            cbm_ffi_mark_written(
                self.targets.add(start).cast(),
                count * size_of::<*const c_char>(),
            );
            cbm_ffi_mark_written(
                self.kinds.add(start).cast(),
                count * size_of::<c_int>(),
            );
        }
        true
    }
}

/// # Safety
/// C lends the live PHP context and nullable NUL-terminated names.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn php_lsp_add_use(
    ctx: *mut PhpContext,
    local: *const c_char,
    target: *const c_char,
    kind: c_int,
) {
    if local.is_null() || target.is_null() {
        return;
    }
    let mut table = unsafe { cbm_php_use_table(ctx) };
    if table.append(local, target, kind) {
        unsafe {
            cbm_ffi_mark_written(
                ptr::from_ref(&table).cast(),
                size_of::<UseTable>(),
            );
            cbm_php_write_use_table(ctx, &table);
        }
    }
}

/// # Safety
/// The context and non-null lookup name stay live through the lookup.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_find_use(
    ctx: *mut PhpContext,
    name: *const c_char,
    kind: c_int,
) -> *const c_char {
    if name.is_null() {
        return ptr::null();
    }
    let table = unsafe { cbm_php_use_table(ctx) };
    let lookup = unsafe { CStr::from_ptr(name) };
    // The native index yields same-name candidates in table order.
    let mut index = unsafe { cbm_php_first_use_index(ctx, name) };
    while index >= 0 {
        let i = index as usize;
        let entry = unsafe { *table.names.add(i) };
        if unsafe { *table.kinds.add(i) } == kind
            && !entry.is_null()
            && unsafe { CStr::from_ptr(entry) } == lookup
        {
            return unsafe { *table.targets.add(i) };
        }
        index = unsafe { cbm_php_next_use_index(ctx, name, index) };
    }
    ptr::null()
}
