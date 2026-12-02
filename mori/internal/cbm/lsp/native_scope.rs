//! Shared lookups on native lexical scopes from scope.h.

use std::ffi::{c_char, c_void};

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
