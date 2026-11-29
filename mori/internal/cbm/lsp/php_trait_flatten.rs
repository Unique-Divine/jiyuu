//! Copy registered PHP trait methods to the class that uses them.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{Type, TypeView, cbm_type_named, view_type};
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_get, cbm_ht_set,
};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_alloc,
    cbm_registry_lookup_type,
};
use crate::php_names::{cbm_arena_sprintf, cbm_php_scope_view};
use crate::php_resolver::native::{
    PhpContext, cbm_php_lookup_type, cbm_php_type_view,
};

#[repr(C)]
struct TraitIndex {
    by_receiver: *mut HashTable,
    indexed_upto: c_int,
    failed: bool,
}

#[repr(C)]
struct MethodIndices {
    items: *mut c_int,
    count: c_int,
    capacity: c_int,
}

#[repr(C)]
pub(crate) struct Method {
    pub(crate) receiver: *const c_char,
    pub(crate) name: *const c_char,
    pub(crate) signature: Type,
    min_params: c_int,
}

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, text: *const c_char) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_php_trait_index(ctx: *mut PhpContext) -> *mut TraitIndex;
    pub(crate) fn cbm_php_registry_func_count(reg: *const TypeRegistry)
    -> c_int;
    pub(crate) fn cbm_php_registry_func_row(
        reg: *const TypeRegistry,
        index: c_int,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_php_method_view(row: *const RegisteredFunc) -> Method;
    fn cbm_php_trait_work_step() -> bool;
    pub(crate) fn cbm_type_func_replace_returns(
        arena: *mut c_void,
        sig: Type,
        returns: *const Type,
    ) -> Type;
    fn cbm_php_add_flattened_method(
        reg: *mut TypeRegistry,
        qn: *const c_char,
        name: *const c_char,
        receiver: *const c_char,
        min_params: c_int,
        signature: Type,
    );
}

impl MethodIndices {
    fn push(&mut self, arena: *mut Arena, index: c_int) -> bool {
        if self.count == self.capacity {
            let Some(capacity) =
                self.capacity.checked_mul(2).map(|value| value.max(4))
            else {
                return false;
            };
            let items = unsafe {
                cbm_arena_alloc(arena, capacity as usize * size_of::<c_int>())
            }
            .cast::<c_int>();
            if items.is_null() {
                return false;
            }
            if self.count != 0 {
                unsafe {
                    ptr::copy_nonoverlapping(
                        self.items,
                        items,
                        self.count as usize,
                    )
                };
            }
            self.items = items;
            self.capacity = capacity;
        }
        unsafe { self.items.add(self.count as usize).write(index) };
        self.count += 1;
        true
    }
}

impl TraitIndex {
    fn sync(
        &mut self,
        arena: *mut Arena,
        reg: *const TypeRegistry,
        end: c_int,
    ) -> bool {
        if self.failed {
            return false;
        }
        if self.by_receiver.is_null() {
            self.by_receiver = unsafe { cbm_ht_create(0) };
            if self.by_receiver.is_null() {
                self.failed = true;
                return false;
            }
        }
        while self.indexed_upto < end {
            unsafe { cbm_php_trait_work_step() };
            let row =
                unsafe { cbm_php_registry_func_row(reg, self.indexed_upto) };
            let receiver = unsafe { cbm_php_method_view(row) }.receiver;
            if !receiver.is_null()
                && !self.record(arena, receiver, self.indexed_upto)
            {
                self.failed = true;
                return false;
            }
            self.indexed_upto += 1;
        }
        true
    }

    fn record(
        &mut self,
        arena: *mut Arena,
        receiver: *const c_char,
        index: c_int,
    ) -> bool {
        let mut ids = unsafe { cbm_ht_get(self.by_receiver, receiver) }
            .cast::<MethodIndices>();
        if ids.is_null() {
            ids = unsafe { cbm_arena_alloc(arena, size_of::<MethodIndices>()) }
                .cast();
            if ids.is_null() {
                return false;
            }
            unsafe {
                ids.write(MethodIndices {
                    items: ptr::null_mut(),
                    count: 0,
                    capacity: 0,
                });
                cbm_ht_set(self.by_receiver, receiver, ids.cast());
            }
        }
        unsafe { &mut *ids }.push(arena, index)
    }
}

struct Flatten<'a> {
    arena: *mut Arena,
    reg: *mut TypeRegistry,
    class: *const c_char,
    trait_qn: &'a CStr,
    alias: *const c_char,
    only: *const c_char,
}

impl Flatten<'_> {
    fn signature(&self, original: Type) -> Type {
        let TypeView::Function(sig) = (unsafe { view_type(original) }) else {
            return original;
        };
        let first = sig.returns().next().unwrap_or(ptr::null());
        let TypeView::Named(name) = (unsafe { view_type(first) }) else {
            return original;
        };
        if name != self.trait_qn {
            return original;
        }
        let bytes = 2 * size_of::<Type>();
        let returns =
            unsafe { cbm_arena_alloc(self.arena, bytes) }.cast::<Type>();
        if returns.is_null() {
            return original;
        }
        unsafe {
            returns.write(cbm_type_named(self.arena.cast(), self.class));
            returns.add(1).write(ptr::null());
            cbm_ffi_mark_written(returns.cast(), bytes);
            cbm_type_func_replace_returns(self.arena.cast(), original, returns)
        }
    }

    fn append(&self, method: Method) {
        if !self.only.is_null()
            && !method.name.is_null()
            && unsafe { CStr::from_ptr(method.name) }
                != unsafe { CStr::from_ptr(self.only) }
        {
            return;
        }
        let name = if self.alias.is_null() {
            method.name
        } else {
            self.alias
        };
        if name.is_null() {
            return;
        }
        let qn = unsafe {
            cbm_arena_sprintf(self.arena, c"%s.%s".as_ptr(), self.class, name)
        };
        let short = unsafe { cbm_arena_strdup(self.arena, name) };
        let signature = self.signature(method.signature);
        // Appending may move the native rows. The method data above is copied.
        unsafe {
            cbm_php_add_flattened_method(
                self.reg,
                qn,
                short,
                self.class,
                method.min_params,
                signature,
            )
        };
    }

    fn indexed(&self, index: &TraitIndex, end: c_int) {
        let ids =
            unsafe { cbm_ht_get(index.by_receiver, self.trait_qn.as_ptr()) }
                .cast::<MethodIndices>();
        if ids.is_null() {
            return;
        }
        let ids = unsafe { &*ids };
        for i in 0..ids.count {
            let position = unsafe { *ids.items.add(i as usize) };
            if position >= end || unsafe { cbm_php_trait_work_step() } {
                break;
            }
            let row = unsafe { cbm_php_registry_func_row(self.reg, position) };
            self.append(unsafe { cbm_php_method_view(row) });
        }
    }

    fn scan(&self, end: c_int) {
        for i in 0..end {
            if unsafe { cbm_php_trait_work_step() } {
                break;
            }
            let row = unsafe { cbm_php_registry_func_row(self.reg, i) };
            let method = unsafe { cbm_php_method_view(row) };
            if !method.receiver.is_null()
                && unsafe { CStr::from_ptr(method.receiver) } == self.trait_qn
            {
                self.append(method);
            }
        }
    }
}

/// # Safety
/// The context and registry are live, and non-null names borrow their arenas.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_flatten_trait_rust(
    ctx: *mut PhpContext,
    reg: *mut TypeRegistry,
    class: *const c_char,
    trait_name: *const c_char,
    alias: *const c_char,
    only: *const c_char,
) {
    if class.is_null() || trait_name.is_null() {
        return;
    }
    let mut ty = unsafe { cbm_registry_lookup_type(reg, trait_name) };
    if ty.is_null() {
        ty = unsafe { cbm_php_lookup_type(&*ctx, trait_name) };
    }
    let canonical = if ty.is_null() {
        trait_name
    } else {
        unsafe { cbm_php_type_view(ty) }.qn
    };
    if canonical.is_null() {
        return;
    }
    let trait_qn = unsafe { CStr::from_ptr(canonical) };
    // Snapshotting the registry bounds prevents the pass from revisiting appended methods.
    if unsafe { CStr::from_ptr(class) } == trait_qn {
        return;
    }
    let end = unsafe { cbm_php_registry_func_count(reg) };
    let arena = unsafe { cbm_php_scope_view(ctx) }.arena;
    let pass = Flatten {
        arena,
        reg,
        class,
        trait_qn,
        alias,
        only,
    };
    let index = unsafe { cbm_php_trait_index(ctx).as_mut() };
    if let Some(index) = index
        && index.sync(arena, reg, end)
    {
        pass.indexed(index, end);
    } else {
        pass.scan(end);
    }
}
