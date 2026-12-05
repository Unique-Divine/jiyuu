//! Unqualified function and type lookup for C and C++.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::c_builtin_names::is_builtin_type;
use crate::c_field_lookup::{RecordRow, VisitShort};
use crate::ffi_output::c_str;
use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::cbm_scope_lookup;
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_sprintf, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_method,
    cbm_registry_lookup_symbol, cbm_registry_lookup_type,
};
use crate::ts_conditional::{ALIAS, cbm_type_resolve_alias};
use crate::ts_type_text::ffi::cbm_type_type_param;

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

/// Matches `CLSPTypeNameLookup`, including the optional defaults array.
#[repr(C)]
pub(crate) struct TypeNameLookup {
    names: NameLookup,
    template_param_names: *const *const c_char,
    template_param_defaults: *const Type,
    template_param_count: c_int,
    in_template: bool,
    cpp_mode: bool,
}

/// C lends live context fields, initialized array prefixes, and NUL-terminated
/// strings. The result is an existing type or a type allocated in the arena.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_resolve_type_name(
    ctx: &TypeNameLookup,
    name: *const c_char,
) -> Type {
    // SAFETY: The caller supplies live resolver state. Both constructors and
    // qualified-name formatting use its native arena.
    unsafe {
        if name.is_null() {
            return cbm_type_unknown();
        }
        let names = &ctx.names;
        let arena = names.arena.cast::<c_void>();
        let spelling = CStr::from_ptr(name);
        if is_builtin_type(spelling.to_bytes()) {
            return cbm_type_builtin(arena, name);
        }

        let scoped = cbm_scope_lookup(names.scope.cast(), name);
        if !scoped.is_null() && (*scoped).kind == ALIAS {
            let resolved = cbm_type_resolve_alias(scoped);
            if !resolved.is_null() && !cbm_type_is_unknown(resolved) {
                return resolved;
            }
        }

        if ctx.in_template && !ctx.template_param_names.is_null() {
            for i in 0..ctx.template_param_count {
                let local = ctx.template_param_names.add(i as usize).read();
                if !local.is_null() && CStr::from_ptr(local) == spelling {
                    if !ctx.template_param_defaults.is_null() {
                        let default =
                            ctx.template_param_defaults.add(i as usize).read();
                        if !default.is_null() {
                            return default;
                        }
                    }
                    return cbm_type_type_param(arena, name);
                }
            }
        }

        for i in 0..names.using_decl_count {
            let local = names.using_decl_names.add(i as usize).read();
            if !local.is_null() && CStr::from_ptr(local) == spelling {
                let imported = names.using_decl_qns.add(i as usize).read();
                let row = cbm_registry_lookup_type(names.registry, imported);
                if !row.is_null() {
                    // CBMRegisteredType starts with its qualified-name pointer.
                    return cbm_type_named(
                        arena,
                        row.cast::<*const c_char>().read(),
                    );
                }
            }
        }

        let format = c_str(c"%s.%s");
        for prefix in [
            names.enclosing_class_qn,
            names.current_namespace,
            names.module_qn,
        ] {
            if !prefix.is_null() {
                let qualified =
                    cbm_arena_sprintf(names.arena, format, prefix, name);
                if !cbm_registry_lookup_type(names.registry, qualified).is_null()
                {
                    return cbm_type_named(arena, qualified);
                }
            }
        }
        for i in 0..names.using_ns_count {
            let prefix = names.using_namespaces.add(i as usize).read();
            if !prefix.is_null() {
                let qualified =
                    cbm_arena_sprintf(names.arena, format, prefix, name);
                if !cbm_registry_lookup_type(names.registry, qualified).is_null()
                {
                    return cbm_type_named(arena, qualified);
                }
            }
        }

        if ctx.cpp_mode {
            let qualified =
                cbm_arena_sprintf(names.arena, c_str(c"std.%s"), name);
            if !cbm_registry_lookup_type(names.registry, qualified).is_null() {
                return cbm_type_named(arena, qualified);
            }
        }

        let fallback = if names.module_qn.is_null() {
            name
        } else {
            cbm_arena_sprintf(names.arena, format, names.module_qn, name)
        };
        cbm_type_named(arena, fallback)
    }
}

struct ScopeClassMatch<'a> {
    suffix: &'a [u8],
    qualified: *const c_char,
}

/// The registry visits rows synchronously. Returning false means the
/// suffix matched two distinct names and no single class can be selected.
unsafe extern "C" fn match_scope_class(
    state: *mut c_void,
    row: RecordRow,
) -> bool {
    if row.qualified_name.is_null() {
        return true;
    }
    // SAFETY: State belongs to the calling search and the registry owns the row name.
    unsafe {
        let state = &mut *state.cast::<ScopeClassMatch<'_>>();
        let candidate = CStr::from_ptr(row.qualified_name).to_bytes();
        if candidate
            .strip_suffix(state.suffix)
            .is_some_and(|prefix| prefix.ends_with(b"."))
        {
            if !state.qualified.is_null()
                && CStr::from_ptr(state.qualified).to_bytes() != candidate
            {
                state.qualified = null();
                return false;
            }
            state.qualified = row.qualified_name;
        }
    }
    true
}

/// C lends a live registry, an arena, optional strings, and its short-name
/// visitor. The visitor retains neither the callback nor its stack state.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_resolve_scope_class(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: *const c_char,
    scope: *const c_char,
    native: *const c_void,
    visit_short: VisitShort,
) -> *const c_char {
    if registry.is_null() || scope.is_null() {
        return null();
    }
    // SAFETY: The caller keeps the scope, module, registry and arena live.
    unsafe {
        let suffix = CStr::from_ptr(scope).to_bytes();
        if suffix.is_empty() {
            return null();
        }
        if !cbm_registry_lookup_type(registry, scope).is_null() {
            return scope;
        }
        if !module.is_null() {
            let prefixed =
                cbm_arena_sprintf(arena, c_str(c"%s.%s"), module, scope);
            if !cbm_registry_lookup_type(registry, prefixed).is_null() {
                return prefixed;
            }
        }

        let short = suffix
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(0, |dot| dot + 1);
        let mut found = ScopeClassMatch {
            suffix,
            qualified: null(),
        };
        visit_short(
            native,
            scope.add(short),
            match_scope_class,
            (&raw mut found).cast(),
        );
        found.qualified
    }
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
        if check_scope
            && !cbm_type_is_unknown(cbm_scope_lookup(ctx.scope.cast(), name))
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
