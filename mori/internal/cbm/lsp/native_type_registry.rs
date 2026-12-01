//! Rust's one declaration of the native arena allocator and type registry
//! lookups.
//!
//! Several Rust modules call these C functions. Declaring each symbol once,
//! over one set of opaque handles, keeps their signatures from drifting apart
//! and avoids `clashing_extern_declarations`. Callers that read fields of a
//! registry row cast the returned pointer to their own `#[repr(C)]` view.

use std::ffi::{c_char, c_int, c_void};

use crate::go_eval::native::Type;

/// A native `CBMArena`.
#[repr(C)]
pub(crate) struct Arena {
    _opaque: [u8; 0],
}

/// A native `CBMTypeRegistry`.
#[repr(C)]
pub(crate) struct TypeRegistry {
    _opaque: [u8; 0],
}

/// A `CBMRegisteredType` row owned by a registry.
#[repr(C)]
pub(crate) struct RegisteredType {
    _opaque: [u8; 0],
}

/// A `CBMRegisteredFunc` row owned by a registry.
#[repr(C)]
pub(crate) struct RegisteredFunc {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    /// Returns `n` bytes from `arena`, or NULL for a NULL arena, a zero size,
    /// or a failed allocation.
    pub(crate) fn cbm_arena_alloc(arena: *mut Arena, n: usize) -> *mut c_void;
    pub(crate) fn cbm_arena_strndup(
        arena: *mut Arena,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;

    pub(crate) fn cbm_arena_strdup(
        arena: *mut Arena,
        name: *const c_char,
    ) -> *mut c_char;

    pub(crate) fn cbm_arena_sprintf(
        arena: *mut Arena,
        format: *const c_char,
        ...
    ) -> *mut c_char;

    pub(crate) fn cbm_registry_finalize(reg: *mut TypeRegistry);

    pub(crate) fn cbm_registry_finalize_into(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
    );

    pub(crate) fn cbm_type_materialize_signature_params(
        arena: *mut Arena,
        texts: *const *const c_char,
        count: c_int,
        parse: unsafe extern "C" fn(
            *mut Arena,
            *const c_char,
            *mut c_void,
        ) -> Type,
        ctx: *mut c_void,
    ) -> *const Type;

    // The registry owns the returned rows; callers keep it alive while they
    // borrow them.
    pub(crate) fn cbm_registry_lookup_type(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> *const RegisteredType;
    pub(crate) fn cbm_registry_lookup_method(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_registry_lookup_method_by_args(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        name: *const c_char,
        count: c_int,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_registry_lookup_func(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_registry_first_own_func(
        registry: *mut TypeRegistry,
        qn: *const c_char,
    ) -> *mut RegisteredFunc;
    pub(crate) fn cbm_registry_first_own_type(
        registry: *mut TypeRegistry,
        qn: *const c_char,
    ) -> *mut RegisteredType;
    pub(crate) fn cbm_registry_lookup_symbol(
        registry: *const TypeRegistry,
        package: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
}
