//! Shared lookups on native lexical scopes from scope.h.

use std::ffi::{c_char, c_void};
use std::ptr;

use crate::go_eval::native::Type;

#[repr(C)]
pub(crate) struct Scope {
    pub(crate) parent: *const Scope,
}

unsafe extern "C" {
    pub(crate) fn cbm_scope_contains(
        scope: *const Scope,
        name: *const c_char,
    ) -> bool;
    pub(crate) fn cbm_scope_lookup(
        scope: *const Scope,
        name: *const c_char,
    ) -> Type;
    pub(crate) fn cbm_scope_lookup_callable(
        scope: *const Scope,
        name: *const c_char,
    ) -> *const c_char;
    pub(crate) fn cbm_scope_lookup_local(
        scope: *const Scope,
        name: *const c_char,
    ) -> *const c_void;
}

#[repr(C)]
struct Binding {
    _name: *const c_char,
    _ty: Type,
    callable_qn: *const c_char,
}

unsafe fn nearest_binding(
    mut scope: *const Scope,
    name: *const c_char,
) -> *const c_void {
    if name.is_null() {
        return ptr::null();
    }
    // SAFETY: C lends each frame in the parent chain and the name throughout
    // this walk. Local lookup returns the original arena row.
    unsafe {
        while !scope.is_null() {
            let binding = cbm_scope_lookup_local(scope, name);
            if !binding.is_null() {
                return binding;
            }
            scope = (*scope).parent;
        }
    }
    ptr::null()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_scope_lookup_binding(
    scope: *const Scope,
    name: *const c_char,
) -> *const c_void {
    // SAFETY: C lends the scope chain and the name for lookup.
    unsafe { nearest_binding(scope, name) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_scope_update_callable(
    scope: *mut Scope,
    name: *const c_char,
    callable_qn: *const c_char,
) -> bool {
    // SAFETY: The mutable scope chain lends its arena rows for the update.
    let binding = unsafe { nearest_binding(scope, name) };
    if binding.is_null() {
        return false;
    }
    // SAFETY: The selected row is live and writable. Only its callable name
    // changes; the row remains in its original frame and index slot.
    unsafe { (*binding.cast_mut().cast::<Binding>()).callable_qn = callable_qn };
    true
}
