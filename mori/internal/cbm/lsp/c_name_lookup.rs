//! Unqualified function-name lookup for C and C++.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::java_access::cbm_type_is_unknown;
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_method,
    cbm_registry_lookup_symbol,
};
use crate::ts_symbols::cbm_scope_lookup;

/// Matches `CLSPNameLookup`. All pointers are borrowed for one lookup.
#[repr(C)]
pub(crate) struct NameLookup {
    pub(crate) arena: *mut Arena,
    registry: *const TypeRegistry,
    pub(crate) scope: *const c_void,
    using_decl_names: *const *const c_char,
    using_decl_qns: *const *const c_char,
    using_decl_count: c_int,
    enclosing_class_qn: *const c_char,
    using_namespaces: *const *const c_char,
    using_ns_count: c_int,
    current_namespace: *const c_char,
    module_qn: *const c_char,
}

/// The row must be null or a live native registry row.
pub(crate) unsafe fn qualified_name(
    row: *const RegisteredFunc,
) -> *const c_char {
    // SAFETY: CBMRegisteredFunc starts with its qualified-name pointer.
    unsafe {
        row.cast::<*const c_char>()
            .as_ref()
            .copied()
            .unwrap_or(null())
    }
}

/// C lends live context fields, initialized array prefixes and NUL-terminated
/// strings. Any returned name belongs to the existing using table or registry.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_resolve_name(
    ctx: &NameLookup,
    name: *const c_char,
    check_scope: bool,
) -> *const c_char {
    if name.is_null() {
        return null();
    }
    // SAFETY: The caller lends the scope, registry, arrays and names. The
    // arena owns each parent namespace copied for a native registry lookup.
    unsafe {
        if check_scope && !cbm_type_is_unknown(cbm_scope_lookup(ctx.scope, name))
        {
            return null();
        }

        let spelling = CStr::from_ptr(name);
        for i in 0..ctx.using_decl_count as usize {
            let local = ctx.using_decl_names.add(i).read();
            if !local.is_null() && CStr::from_ptr(local) == spelling {
                return ctx.using_decl_qns.add(i).read();
            }
        }

        let method = cbm_registry_lookup_method(
            ctx.registry,
            ctx.enclosing_class_qn,
            name,
        );
        if !method.is_null() {
            return qualified_name(method);
        }

        for i in 0..ctx.using_ns_count as usize {
            let namespace = ctx.using_namespaces.add(i).read();
            let row = cbm_registry_lookup_symbol(ctx.registry, namespace, name);
            if !row.is_null() {
                return qualified_name(row);
            }
        }

        let mut namespace = ctx.current_namespace;
        while !namespace.is_null() {
            let bytes = CStr::from_ptr(namespace).to_bytes();
            if bytes.is_empty() {
                break;
            }
            let row = cbm_registry_lookup_symbol(ctx.registry, namespace, name);
            if !row.is_null() {
                return qualified_name(row);
            }
            let Some(dot) = bytes.iter().rposition(|&byte| byte == b'.') else {
                break;
            };
            namespace = cbm_arena_strndup(ctx.arena, namespace, dot);
        }

        let module_row =
            cbm_registry_lookup_symbol(ctx.registry, ctx.module_qn, name);
        if !module_row.is_null() {
            return qualified_name(module_row);
        }
        qualified_name(cbm_registry_lookup_func(ctx.registry, name))
    }
}
