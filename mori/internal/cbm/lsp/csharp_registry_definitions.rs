//! Register C# definition rows and refine their ordered signatures.

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::csharp_expression_types::{
    cbm_cs_expression_view, cbm_cs_function_signature,
};
use crate::csharp_file_bodies::{cbm_cs_add_using_scoped, copy_into_arena};
use crate::csharp_type_names::{
    CSharpContext, Name, USING_ALIAS, USING_NAMESPACE, cbm_cs_normalize_name,
    cbm_cs_predefined_alias, cbm_cs_resolve_type_name, name, resolve_parent,
};
use crate::go_eval::native::{
    TYPE_FUNC, Type, cbm_type_func, cbm_type_named, cbm_type_unknown,
};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_sprintf, cbm_arena_strndup,
    cbm_registry_finalize, cbm_type_materialize_signature_params,
};
use crate::php_trait_flatten::cbm_type_func_replace_returns;

#[repr(C)]
struct Definition {
    qualified: Name,
    short: Name,
    label: Name,
    module: Name,
    namespace: Name,
    receiver: Name,
    bases: *const Name,
    embedded: Name,
    returns: Name,
    params: *const Name,
    param_count: c_int,
    csharp: bool,
    interface: bool,
    type_param_count: u8,
    partial: bool,
    usings: Name,
    file_path: Name,
}

#[repr(C)]
struct FileResult {
    _opaque: [u8; 0],
}

#[repr(C)]
struct CrossDefinition {
    _opaque: [u8; 0],
}

#[repr(C)]
pub(crate) struct LocalFunctions {
    _opaque: [u8; 0],
}

#[repr(C)]
struct TypeSeed {
    qualified: Name,
    short: Name,
    namespace: Name,
    parents: *const Name,
    interface: bool,
    type_param_count: u8,
    partial: bool,
    file_path: Name,
}

unsafe extern "C" {
    fn cbm_cs_local_def(file: *const FileResult, index: c_int) -> Definition;
    fn cbm_cs_cross_def(
        defs: *const CrossDefinition,
        index: c_int,
    ) -> Definition;
    fn cbm_cs_add_type_row(registry: *mut TypeRegistry, seed: &TypeSeed);
    fn cbm_cs_add_function_row(
        registry: *mut TypeRegistry,
        qualified: Name,
        short: Name,
        receiver: Name,
        signature: Type,
    );
    fn cbm_cs_cross_signature(
        arena: *mut Arena,
        registry: *const TypeRegistry,
        module: Name,
        file_path: Name,
        returns: Name,
        params: *const Name,
        count: c_int,
    ) -> Type;
    fn cbm_cs_definition_context(
        arena: *mut Arena,
        registry: *const TypeRegistry,
        module: Name,
        file_path: Name,
        namespace: Name,
    ) -> *mut CSharpContext;
    fn cbm_cs_type_row_count(registry: *const TypeRegistry) -> c_int;
    fn cbm_cs_set_parents(
        registry: *mut TypeRegistry,
        index: c_int,
        parents: *const Name,
    );
    fn cbm_cs_new_cross_registry(arena: *mut Arena) -> *mut TypeRegistry;
    fn cbm_cs_seal_registry(registry: *mut TypeRegistry);
    fn cbm_csharp_stdlib_register(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
    );
    pub(crate) fn cbm_cs_first_local_function(
        rows: *mut LocalFunctions,
        qualified: Name,
    ) -> *mut RegisteredFunc;
    pub(crate) fn cbm_cs_set_signature(
        row: *mut RegisteredFunc,
        signature: Type,
    );
}

fn is_type(label: &CStr) -> bool {
    matches!(
        label.to_bytes(),
        b"Class" | b"Interface" | b"Struct" | b"Record" | b"Enum" | b"Type"
    )
}

fn is_function(label: &CStr) -> bool {
    matches!(label.to_bytes(), b"Method" | b"Function")
}

fn top_level_namespace(def: &Definition) -> Name {
    // SAFETY: The definition view lends all its text fields.
    unsafe {
        let (Some(qualified), Some(module), Some(short)) =
            (name(def.qualified), name(def.module), name(def.short))
        else {
            return ptr::null();
        };
        if qualified
            .to_bytes()
            .strip_prefix(module.to_bytes())
            .and_then(|tail| tail.strip_prefix(b"."))
            == Some(short.to_bytes())
        {
            def.namespace
        } else {
            ptr::null()
        }
    }
}

fn local_parents(arena: *mut Arena, def: &Definition) -> *const Name {
    let mut parents = Vec::new();
    let mut cursor = def.bases;
    // SAFETY: The native definition lends a NUL-terminated list of base names.
    unsafe {
        while let Some(base) = cursor.as_ref().and_then(|&base| name(base)) {
            let qualified =
                if !def.module.is_null() && !base.to_bytes().contains(&b'.') {
                    cbm_arena_sprintf(
                        arena,
                        c"%s.%s".as_ptr(),
                        def.module,
                        base.as_ptr(),
                    )
                } else {
                    base.as_ptr()
                };
            parents.push(qualified);
            cursor = cursor.add(1);
        }
    }
    if parents.is_empty() {
        return ptr::null();
    }
    parents.push(ptr::null());
    copy_into_arena(arena, &parents).unwrap_or(ptr::null_mut())
}

fn cross_parents(arena: *mut Arena, def: &Definition) -> *const Name {
    // SAFETY: The native definition lends its encoded base list until this call returns.
    unsafe {
        let Some(embedded) = name(def.embedded).filter(|text| !text.is_empty())
        else {
            return ptr::null();
        };
        let mut parents: Vec<Name> = embedded
            .to_bytes()
            .split(|&byte| byte == b'|')
            .filter(|part| !part.is_empty())
            .map(|part| {
                cbm_arena_strndup(arena, part.as_ptr().cast(), part.len())
                    .cast_const()
            })
            .collect();
        parents.push(ptr::null());
        copy_into_arena(arena, &parents).unwrap_or(ptr::null_mut())
    }
}

fn parse_type_text(
    ctx: *mut CSharpContext,
    arena: *mut Arena,
    raw: Name,
) -> Type {
    // SAFETY: The parser borrows the input spelling, context and arena.
    unsafe {
        let Some(raw) = name(raw) else {
            return cbm_type_unknown();
        };
        let bytes = raw.to_bytes();
        let start = bytes.iter().position(|byte| !matches!(byte, b' ' | b':'));
        let end = bytes.iter().rposition(|byte| !matches!(byte, b' ' | b'?'));
        let (Some(start), Some(end)) = (start, end) else {
            return cbm_type_unknown();
        };
        if end < start {
            return cbm_type_unknown();
        }
        let trimmed =
            cbm_arena_strndup(arena, raw.as_ptr().add(start), end - start + 1);
        let resolved = cbm_cs_resolve_type_name(ctx, trimmed);
        if resolved.is_null() {
            return cbm_type_unknown();
        }
        let alias = cbm_cs_predefined_alias(resolved);
        cbm_type_named(
            arena.cast(),
            if alias.is_null() { resolved } else { alias },
        )
    }
}

unsafe extern "C" fn parse_parameter(
    arena: *mut Arena,
    text: Name,
    ctx: *mut c_void,
) -> Type {
    if ctx.is_null() {
        unsafe { cbm_type_unknown() }
    } else {
        parse_type_text(ctx.cast(), arena, text)
    }
}

/// The registry materializer lends the source parameter array and its file context.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_make_definition_signature(
    ctx: *mut CSharpContext,
    returns: Name,
    params: *const Name,
    count: c_int,
) -> Type {
    unsafe {
        let arena = cbm_cs_expression_view(ctx).arena;
        let returns = [parse_type_text(ctx, arena, returns), ptr::null()];
        let returns =
            copy_into_arena(arena, &returns).unwrap_or(ptr::null_mut());
        let params = cbm_type_materialize_signature_params(
            arena,
            params,
            count,
            parse_parameter,
            ctx.cast(),
        );
        cbm_type_func(arena.cast(), ptr::null(), params, returns)
    }
}

unsafe fn add_type(
    registry: *mut TypeRegistry,
    def: &Definition,
    parents: *const Name,
    interface: bool,
) {
    unsafe {
        cbm_cs_add_type_row(
            registry,
            &TypeSeed {
                qualified: def.qualified,
                short: def.short,
                namespace: top_level_namespace(def),
                parents,
                interface,
                type_param_count: def.type_param_count,
                partial: def.partial,
                file_path: def.file_path,
            },
        );
    }
}

/// The file owns the definition array. The native registry owns the rows.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_seed_local_definitions(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    file: *const FileResult,
    count: c_int,
) {
    unsafe {
        for index in 0..count {
            let def = cbm_cs_local_def(file, index);
            let Some(label) = name(def.label) else {
                continue;
            };
            if def.qualified.is_null() || def.short.is_null() {
                continue;
            }
            if is_type(label) {
                add_type(
                    registry,
                    &def,
                    local_parents(arena, &def),
                    label == c"Interface",
                );
            } else if is_function(label) {
                let receiver = if label == c"Method" {
                    def.receiver
                } else {
                    ptr::null()
                };
                let returns =
                    copy_into_arena(arena, &[cbm_type_unknown(), ptr::null()])
                        .unwrap_or(ptr::null_mut());
                let signature = cbm_type_func(
                    arena.cast(),
                    ptr::null(),
                    ptr::null(),
                    returns,
                );
                cbm_cs_add_function_row(
                    registry,
                    def.qualified,
                    def.short,
                    receiver,
                    signature,
                );
            }
        }
    }
}

/// The file and scratch lookup table remain live while signatures are updated.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_refine_definition_signatures(
    ctx: *mut CSharpContext,
    file: *const FileResult,
    count: c_int,
    rows: *mut LocalFunctions,
) {
    unsafe {
        let arena = cbm_cs_expression_view(ctx).arena;
        for index in 0..count {
            let def = cbm_cs_local_def(file, index);
            if def.qualified.is_null()
                || !name(def.label).is_some_and(is_function)
                || (def.params.is_null() && def.param_count <= 0)
            {
                continue;
            }
            let params = cbm_type_materialize_signature_params(
                arena,
                def.params,
                def.param_count,
                parse_parameter,
                ctx.cast(),
            );
            let row = cbm_cs_first_local_function(rows, def.qualified);
            if !row.is_null() {
                let old = cbm_cs_function_signature(row);
                let returns = old
                    .as_ref()
                    .filter(|ty| ty.kind == TYPE_FUNC)
                    .map_or(ptr::null(), |ty| ty.data.signature.returns);
                let signature =
                    cbm_type_func(arena.cast(), ptr::null(), params, returns);
                cbm_cs_set_signature(row, signature);
            }
        }
        for index in 0..count {
            let def = cbm_cs_local_def(file, index);
            if def.qualified.is_null()
                || def.returns.is_null()
                || !name(def.label).is_some_and(is_function)
            {
                continue;
            }
            let ty = parse_type_text(ctx, arena, def.returns);
            let row = cbm_cs_first_local_function(rows, def.qualified);
            if !row.is_null()
                && let Some(returns) = copy_into_arena(arena, &[ty, ptr::null()])
            {
                let signature = cbm_type_func_replace_returns(
                    arena.cast(),
                    cbm_cs_function_signature(row),
                    returns,
                );
                cbm_cs_set_signature(row, signature);
            }
        }
    }
}

unsafe fn add_cross(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    def: &Definition,
    label: &CStr,
) {
    unsafe {
        if def.qualified.is_null() || def.short.is_null() {
            return;
        }
        if is_type(label) {
            add_type(
                registry,
                def,
                cross_parents(arena, def),
                def.interface || label == c"Interface",
            );
        } else if is_function(label) {
            let receiver = if label == c"Method" {
                def.receiver
            } else {
                ptr::null()
            };
            let signature = cbm_cs_cross_signature(
                arena,
                registry,
                def.module,
                def.file_path,
                def.returns,
                def.params,
                def.param_count,
            );
            cbm_cs_add_function_row(
                registry,
                def.qualified,
                def.short,
                receiver,
                signature,
            );
        }
    }
}

/// The context that the type's file gives to the names in its declaration.
unsafe fn declaration_context(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    def: &Definition,
) -> *mut CSharpContext {
    // SAFETY: The definition lends its text and the arena owns the context.
    unsafe {
        let ctx = cbm_cs_definition_context(
            arena,
            registry,
            def.module,
            def.file_path,
            def.namespace,
        );
        if ctx.is_null() {
            return ctx;
        }
        let usings = name(def.usings).unwrap_or(c"").to_bytes();
        for using in usings.split(|&byte| byte == b'|') {
            let inside = using.strip_prefix(b"+");
            let using = inside.unwrap_or(using);
            let equals = using.iter().position(|&byte| byte == b'=');
            let (kind, local, target) = match equals {
                Some(at) => (USING_ALIAS, &using[..at], &using[at + 1..]),
                None => (USING_NAMESPACE, &using[..0], using),
            };
            if target.is_empty() {
                continue;
            }
            let copy = |text: &[u8]| {
                cbm_arena_strndup(arena, text.as_ptr().cast(), text.len())
            };
            let target = cbm_cs_normalize_name(arena, copy(target));
            cbm_cs_add_using_scoped(
                ctx,
                kind,
                copy(local),
                target,
                false,
                inside.is_some(),
            );
        }
        ctx
    }
}

/// Replace the parents' names, as written, by the names of their declarations.
/// A name that leads to no type or to several stays as it is.
unsafe fn resolve_parents(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    rows: &[(c_int, Definition)],
) {
    // The declarations of one file follow each other and share a context.
    let mut last: Option<(&Definition, *mut CSharpContext)> = None;
    // SAFETY: The rows are in the registry, which no caller has yet. The
    // definitions lend their text, and the arena owns every new name.
    unsafe {
        for (row, def) in rows {
            let same_file = last.filter(|(previous, _)| {
                name(previous.module) == name(def.module)
                    && name(previous.file_path) == name(def.file_path)
                    && name(previous.namespace) == name(def.namespace)
                    && name(previous.usings) == name(def.usings)
            });
            let ctx = match same_file {
                Some((_, ctx)) => ctx,
                None => declaration_context(arena, registry, def),
            };
            last = Some((def, ctx));
            let (Some(own), false) = (name(def.qualified), ctx.is_null()) else {
                continue;
            };
            let mut parents: Vec<Name> = name(def.embedded)
                .unwrap_or(c"")
                .to_bytes()
                .split(|&byte| byte == b'|')
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let raw = cbm_arena_strndup(
                        arena,
                        part.as_ptr().cast(),
                        part.len(),
                    );
                    name(raw)
                        .and_then(|raw| resolve_parent(ctx, own, raw))
                        .unwrap_or(raw)
                })
                .collect();
            parents.push(ptr::null());
            if let Some(parents) = copy_into_arena(arena, &parents) {
                cbm_cs_set_parents(registry, *row, parents);
            }
        }
    }
}

/// The per-file registry reads definitions in their original order.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_register_cross_definitions(
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    defs: *const CrossDefinition,
    count: c_int,
) {
    unsafe {
        for index in 0..count {
            let def = cbm_cs_cross_def(defs, index);
            if let Some(label) = name(def.label) {
                add_cross(arena, registry, &def, label);
            }
        }
    }
}

/// C lends the definition array. The caller's arena owns the shared registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_build_cross_registry(
    arena: *mut Arena,
    defs: *const CrossDefinition,
    count: c_int,
) -> *mut TypeRegistry {
    unsafe {
        let registry = cbm_cs_new_cross_registry(arena);
        if registry.is_null() {
            return registry;
        }
        cbm_csharp_stdlib_register(registry, arena);
        // Qualify signatures only after every C# type is visible and indexed.
        let mut children = Vec::new();
        for types in [true, false] {
            for index in 0..count {
                let def = cbm_cs_cross_def(defs, index);
                if def.csharp
                    && let Some(label) = name(def.label)
                    && is_type(label) == types
                {
                    let row = cbm_cs_type_row_count(registry);
                    add_cross(arena, registry, &def, label);
                    // A nested type has no namespace here, nor has a type in a
                    // file that did not parse cleanly.
                    if cbm_cs_type_row_count(registry) > row
                        && !def.embedded.is_null()
                        && !def.namespace.is_null()
                    {
                        children.push((row, def));
                    }
                }
            }
            cbm_registry_finalize(registry);
            if types {
                resolve_parents(arena, registry, &children);
            }
        }
        cbm_cs_seal_registry(registry);
        registry
    }
}
