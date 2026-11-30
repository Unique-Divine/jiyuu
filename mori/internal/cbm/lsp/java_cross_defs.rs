//! Register cross-file Java definition rows in their supplied order.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::Type;
use crate::java_file_defs::{
    arena_list, cbm_java_add_file_func, cbm_java_add_file_type,
    cbm_java_file_signature_params, java_parse_signature_text, nonempty,
};
use crate::java_type_node::cbm_arena_strndup;
use crate::native_type_registry::{Arena, TypeRegistry};

type Names = *const *const c_char;

#[repr(C)]
struct Definition {
    qualified: *const c_char,
    name: *const c_char,
    label: *const c_char,
    namespace: *const c_char,
    module: *const c_char,
    receiver: *const c_char,
    embedded: *const c_char,
    returns: *const c_char,
    params: Names,
    arity: c_int,
    interface: bool,
}

unsafe extern "C" {
    fn cbm_java_cross_definition(
        defs: *const c_void,
        index: c_int,
    ) -> Definition;
}

// C lends a terminated string, or NULL when bases are absent.
unsafe fn embedded_names(arena: *mut Arena, text: *const c_char) -> Names {
    // SAFETY: A present string is live for this registration.
    unsafe {
        if !nonempty(text) {
            return null();
        }
        let parts = CStr::from_ptr(text)
            .to_bytes()
            .split(|&byte| byte == b'|')
            .filter(|part| !part.is_empty());
        arena_list(
            arena,
            parts.clone().count(),
            parts.map(|part| {
                cbm_arena_strndup(arena.cast(), part.as_ptr().cast(), part.len())
                    .cast_const()
            }),
        )
    }
}

// Return qualification historically uses only the defining module.
unsafe fn first_return(arena: *mut Arena, def: &Definition) -> Type {
    // SAFETY: A present return carrier is a borrowed C string.
    unsafe {
        if !nonempty(def.returns) {
            return null();
        }
        let text = CStr::from_ptr(def.returns).to_bytes();
        let first = text
            .iter()
            .position(|&byte| byte == b'|')
            .map_or(def.returns, |bar| {
                cbm_arena_strndup(arena.cast(), def.returns, bar)
            });
        java_parse_signature_text(arena, first, null(), def.module, null())
    }
}

/// # Safety
///
/// The native caller lends an arena, registry and an array of `count`
/// definitions. The rows' strings outlive the registry that borrows them.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_register_cross_defs(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    defs: *const c_void,
    count: c_int,
) {
    // SAFETY: Indices address the caller's array. The native registry owns
    // the rows and borrows strings and allocated types from live arenas.
    unsafe {
        for i in 0..count {
            let def = cbm_java_cross_definition(defs, i);
            if def.qualified.is_null()
                || def.name.is_null()
                || def.label.is_null()
            {
                continue;
            }
            let label = CStr::from_ptr(def.label).to_bytes();
            match label {
                b"Class" | b"Interface" | b"Enum" | b"Type" => {
                    let namespace = if nonempty(def.namespace) {
                        def.namespace
                    } else if nonempty(def.module) {
                        def.module
                    } else {
                        def.qualified
                    };
                    cbm_java_add_file_type(
                        registry,
                        def.qualified,
                        def.name,
                        namespace,
                        label == b"Interface" || def.interface,
                        embedded_names(arena, def.embedded),
                    );
                }
                b"Method" | b"Function" | b"Constructor" => {
                    let params = cbm_java_file_signature_params(
                        arena,
                        def.params,
                        def.arity,
                        def.receiver,
                        def.module,
                        registry,
                    );
                    let ret = first_return(arena, &def);
                    let returns = if ret.is_null() {
                        null()
                    } else {
                        arena_list(arena, 1, std::iter::once(ret))
                    };
                    cbm_java_add_file_func(
                        registry,
                        arena,
                        def.qualified,
                        def.name,
                        def.receiver,
                        null(),
                        params,
                        returns,
                    );
                }
                _ => {}
            }
        }
    }
}
