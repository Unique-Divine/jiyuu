//! Register Kotlin cross-file types and callable signatures.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_func};
use crate::kotlin_signature_types::{
    cbm_kotlin_cross_return_type, cbm_kotlin_signature_parse_type,
};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strndup,
    cbm_type_materialize_signature_params,
};

type Name = *const c_char;

#[repr(C)]
struct Definition {
    qualified: Name,
    name: Name,
    label: Name,
    receiver: Name,
    namespace: Name,
    module: Name,
    returns: Name,
    bases: Name,
    params: *const Name,
    param_count: c_int,
    interface: bool,
}

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_add_cross_type(
        reg: *mut TypeRegistry,
        name: Name,
        qualified: Name,
        interface: bool,
        bases: *const Name,
        field_map: *const c_void,
    );
    fn cbm_kotlin_add_cross_func(
        reg: *mut TypeRegistry,
        name: Name,
        qualified: Name,
        receiver: Name,
        signature: Type,
    );
}

unsafe extern "C" fn parse_signature_type(
    arena: *mut Arena,
    text: Name,
    ctx: *mut c_void,
) -> Type {
    // SAFETY: The materializer calls this synchronously with a live definition.
    let def = unsafe { &*ctx.cast::<Definition>() };
    unsafe {
        cbm_kotlin_signature_parse_type(
            arena.cast(),
            text,
            def.namespace,
            def.module,
        )
    }
}

unsafe fn signature(arena: *mut Arena, def: &Definition) -> Type {
    // SAFETY: The definition's strings and the output arena remain live.
    unsafe {
        let ret = cbm_kotlin_cross_return_type(
            arena.cast(),
            def.returns,
            def.namespace,
        );
        let params = cbm_type_materialize_signature_params(
            arena,
            def.params,
            def.param_count,
            parse_signature_type,
            ptr::from_ref(def).cast_mut().cast(),
        );
        let mut returns = ptr::null_mut();
        if !ret.is_null() && !cbm_type_is_unknown(ret) {
            returns =
                cbm_arena_alloc(arena, 2 * size_of::<Type>()).cast::<Type>();
            if returns.is_null() {
                return ptr::null();
            }
            returns.write(ret);
            returns.add(1).write(ptr::null());
            ffi_output::written(returns, 2);
        }
        cbm_type_func(arena.cast(), ptr::null(), params, returns)
    }
}

unsafe fn parents(arena: *mut Arena, bases: Name) -> *const Name {
    if bases.is_null() {
        return ptr::null();
    }
    // SAFETY: A non-null bases pointer is a live C string.
    let bases = unsafe { CStr::from_ptr(bases).to_bytes() };
    if bases.is_empty() {
        return ptr::null();
    }
    let parts = bases.split(|&byte| byte == b'|');
    let slots = parts.clone().count() + 1;

    // SAFETY: The arena owns the terminated pointer array and copied names.
    unsafe {
        let names =
            cbm_arena_alloc(arena, slots * size_of::<Name>()).cast::<Name>();
        if names.is_null() {
            return ptr::null();
        }
        let mut len = 0;
        for part in parts.filter(|part| !part.is_empty()) {
            names.add(len).write(cbm_arena_strndup(
                arena,
                part.as_ptr().cast(),
                part.len(),
            ));
            len += 1;
        }
        names.add(len).write(ptr::null());
        ffi_output::written(names, len + 1);
        names
    }
}

/// # Safety
///
/// The registry and arena are live. The definition and non-null field map
/// borrow caller-owned data. Definition names retained by the registry stay
/// live for its lifetime.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_register_cross_def(
    reg: *mut TypeRegistry,
    arena: *mut Arena,
    def: &Definition,
    field_map: *const c_void,
) {
    if def.qualified.is_null() || def.name.is_null() || def.label.is_null() {
        return;
    }
    // SAFETY: The callback receives the live registry, arena-backed arrays, and strings.
    unsafe {
        let label = CStr::from_ptr(def.label).to_bytes();
        match label {
            b"Class" | b"Interface" | b"Enum" | b"Type" => {
                let bases = parents(arena, def.bases);
                cbm_kotlin_add_cross_type(
                    reg,
                    def.name,
                    def.qualified,
                    label == b"Interface" || def.interface,
                    bases,
                    field_map,
                );
            }
            b"Method" | b"Function" | b"Constructor" => {
                let ty = signature(arena, def);
                cbm_kotlin_add_cross_func(
                    reg,
                    def.name,
                    def.qualified,
                    def.receiver,
                    ty,
                );
            }
            _ => {}
        }
    }
}
