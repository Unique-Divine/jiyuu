//! Store and look up aliases declared by PHPDoc in one file.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::php_resolver::native::PhpContext;

#[repr(C)]
struct Aliases {
    arena: *mut Arena,
    names: *mut *const c_char,
    types: *mut Type,
    count: c_int,
    capacity: c_int,
}

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, text: *const c_char) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_doc_alias_table(ctx: *const PhpContext) -> Aliases;
    fn cbm_php_write_doc_alias_table(ctx: *mut PhpContext, aliases: &Aliases);
}

impl Aliases {
    fn index_of(&self, wanted: &CStr) -> Option<usize> {
        for i in 0..self.count as usize {
            let name = unsafe { *self.names.add(i) };
            if !name.is_null() && unsafe { CStr::from_ptr(name) } == wanted {
                return Some(i);
            }
        }
        None
    }

    fn grow(&mut self) -> bool {
        let Some(capacity) =
            self.capacity.checked_mul(2).map(|capacity| capacity.max(8))
        else {
            return false;
        };
        let span = capacity as usize + 1;
        let names = unsafe {
            cbm_arena_alloc(self.arena, span * size_of::<*const c_char>())
        }
        .cast::<*const c_char>();
        let types =
            unsafe { cbm_arena_alloc(self.arena, span * size_of::<Type>()) }
                .cast::<Type>();
        if names.is_null() || types.is_null() {
            return false;
        }
        if self.count != 0 {
            let count = self.count as usize;
            unsafe {
                ptr::copy_nonoverlapping(self.names, names, count);
                ptr::copy_nonoverlapping(self.types, types, count);
            }
        }
        self.names = names;
        self.types = types;
        self.capacity = capacity;
        true
    }

    fn append(&mut self, name: &CStr, ty: Type) -> bool {
        if self.index_of(name).is_some() {
            return false;
        }
        let grow = self.count >= self.capacity;
        if grow && !self.grow() {
            return false;
        }
        let i = self.count as usize;
        unsafe {
            self.names
                .add(i)
                .write(cbm_arena_strdup(self.arena, name.as_ptr()));
            self.types.add(i).write(ty);
        }
        self.count += 1;
        let start = if grow { 0 } else { i };
        let count = self.count as usize - start;
        unsafe {
            cbm_ffi_mark_written(
                self.names.add(start).cast(),
                count * size_of::<*const c_char>(),
            );
            cbm_ffi_mark_written(
                self.types.add(start).cast(),
                count * size_of::<Type>(),
            );
        }
        true
    }
}

/// # Safety
/// Non-null arguments borrow the file context, alias name, and type.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_add_phpstan_alias(
    ctx: *mut PhpContext,
    name: *const c_char,
    ty: Type,
) {
    if ctx.is_null() || name.is_null() || ty.is_null() {
        return;
    }
    let mut aliases = unsafe { cbm_php_doc_alias_table(ctx) };
    if aliases.append(unsafe { CStr::from_ptr(name) }, ty) {
        unsafe {
            cbm_ffi_mark_written(
                ptr::from_ref(&aliases).cast(),
                size_of::<Aliases>(),
            );
            cbm_php_write_doc_alias_table(ctx, &aliases);
        }
    }
}

/// # Safety
/// Non-null arguments borrow the file context and lookup name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_lookup_phpstan_alias(
    ctx: *mut PhpContext,
    name: *const c_char,
) -> Type {
    if ctx.is_null() || name.is_null() {
        return ptr::null();
    }
    let aliases = unsafe { cbm_php_doc_alias_table(ctx) };
    aliases
        .index_of(unsafe { CStr::from_ptr(name) })
        .map_or(ptr::null(), |i| unsafe { *aliases.types.add(i) })
}
