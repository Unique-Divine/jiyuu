//! Collect the Rust resolver's ordered use aliases and glob imports.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::ffi_output;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strdup,
    cbm_registry_lookup_func, cbm_registry_lookup_type,
};
use crate::rust_expr_calls::cbm_rust_expr_function;
use crate::rust_path::{cbm_rust_path_normalize, leaf};

type Names = *mut *const c_char;

#[repr(C)]
struct ImportTable {
    arena: *mut Arena,
    local_names: *mut Names,
    module_paths: *mut Names,
    use_count: *mut c_int,
    glob_modules: *mut Names,
    glob_count: *mut c_int,
    scope: *mut *const c_void,
    module: *const c_char,
}

unsafe extern "C" {
    fn cbm_rust_import_table(ctx: *mut c_void) -> ImportTable;
    fn cbm_rust_use_first_row(ctx: *mut c_void, name: *const c_char) -> c_int;
    fn cbm_rust_use_add_row(
        ctx: *mut c_void,
        name: *const c_char,
        row: c_int,
    ) -> bool;
}

/// # Safety
/// A non-null context lends its ordered import table and a live alias string.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_resolve_use(
    ctx: *mut c_void,
    alias: *const c_char,
) -> *const c_char {
    if ctx.is_null() || alias.is_null() {
        return ptr::null();
    }
    // SAFETY: A nonnegative native index names the first matching table row.
    unsafe {
        let row = cbm_rust_use_first_row(ctx, alias);
        if row < 0 {
            return ptr::null();
        }
        let table = cbm_rust_import_table(ctx);
        *(*table.module_paths).add(row as usize)
    }
}

/// What a name means at the top level of the file, outside its inline modules.
///
/// # Safety
/// The context lends its ordered import table and a live alias string.
pub(super) unsafe fn file_import(
    ctx: *mut c_void,
    alias: *const c_char,
) -> *const c_char {
    // SAFETY: The live context owns its scope, which is put back.
    unsafe {
        let scope = cbm_rust_import_table(ctx).scope;
        let current = scope.read();
        ffi_output::write(scope, ptr::null());
        let import = cbm_rust_resolve_use(ctx, alias);
        ffi_output::write(scope, current);
        import
    }
}

/// # Safety
/// The existing list is either null or contains its initialized rows.
unsafe fn grow_names(
    arena: *mut Arena,
    names: Names,
    count: usize,
    step: usize,
) -> Names {
    let Some(bytes) = count
        .checked_add(step + 1)
        .and_then(|n| n.checked_mul(size_of::<*const c_char>()))
    else {
        return ptr::null_mut();
    };
    // SAFETY: The caller lends the table's live arena for a new list.
    let grown = unsafe { cbm_arena_alloc(arena, bytes) }.cast::<*const c_char>();
    if !grown.is_null() && !names.is_null() && count != 0 {
        // SAFETY: Both arrays hold at least count slots and never overlap.
        unsafe {
            ptr::copy_nonoverlapping(names, grown, count);
            ffi_output::written(grown, count);
        }
    }
    grown
}

/// # Safety
/// A non-null context is live and extends its table exclusively. Non-null
/// names are NUL-terminated and stay live through the call.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn rust_lsp_add_use(
    ctx: *mut c_void,
    local: *const c_char,
    path: *const c_char,
) {
    if ctx.is_null() || local.is_null() || path.is_null() {
        return;
    }
    // SAFETY: The native context lends its initialized import table fields.
    unsafe {
        let table = cbm_rust_import_table(ctx);
        let count = *table.use_count;
        let Some(next) = count.checked_add(1) else {
            return;
        };
        let index = count as usize;
        if index.is_multiple_of(32) {
            let names = grow_names(table.arena, *table.local_names, index, 32);
            let paths = grow_names(table.arena, *table.module_paths, index, 32);
            if names.is_null() || paths.is_null() {
                return;
            }
            ffi_output::write(table.local_names, names);
            ffi_output::write(table.module_paths, paths);
        }
        let local = cbm_arena_strdup(table.arena, local);
        if local.is_null() || !cbm_rust_use_add_row(ctx, local, count) {
            return;
        }
        ffi_output::write((*table.local_names).add(index), local);
        ffi_output::write(
            (*table.module_paths).add(index),
            cbm_arena_strdup(table.arena, path),
        );
        ffi_output::write(table.use_count, next);
    }
}

/// What the project-wide run knows about graph names.
pub(super) struct Resolved<'a> {
    pub(super) registry: *const TypeRegistry,
    pub(super) own_names: HashSet<&'a [u8]>,
}

/// The functions, types and traits that a file defines at its top level.
pub(super) fn own_names<'a>(
    root: BorrowedNode<'a>,
    source: &'a [u8],
) -> HashSet<&'a [u8]> {
    root.children()
        .filter(|item| {
            matches!(
                item.kind().to_bytes(),
                b"function_item"
                    | b"struct_item"
                    | b"enum_item"
                    | b"union_item"
                    | b"type_item"
                    | b"trait_item"
            )
        })
        .filter_map(|item| item.field(c"name")?.text(source))
        .collect()
}

/// Add the pipeline's imports. It lists them without their modules, so a name
/// that the file already imports somewhere stays in the module it is in.
///
/// With `resolved`, the paths are graph names. One replaces the text of a
/// `use` for a name that is imported once, unless the text already names a
/// definition. For a name imported in several places, the list does not say
/// which one it means. The same goes for a name that the file also defines,
/// which Rust allows only under different `cfg` conditions. No `use` can import
/// a method, so such a path is wrong.
///
/// # Safety
/// The context is live and extends its table exclusively. Every name is
/// NUL-terminated and stays live through the call.
pub(super) unsafe fn add_pipeline_imports<'a>(
    ctx: *mut c_void,
    imports: impl Iterator<Item = (&'a CStr, &'a CStr)>,
    resolved: Option<Resolved<'_>>,
) {
    // SAFETY: The context lends its initialized import table fields.
    let table = unsafe { cbm_rust_import_table(ctx) };
    let registry = resolved.as_ref().map(|resolved| resolved.registry);
    // The only row of each name, or none if the name has another meaning too.
    let mut bound = HashMap::<&CStr, Option<usize>>::new();
    // SAFETY: The table holds use_count rows with names in the live arena.
    unsafe {
        for row in 0..*table.use_count as usize {
            let name = CStr::from_ptr(*(*table.local_names).add(row));
            let own = resolved.as_ref().is_some_and(|resolved| {
                resolved.own_names.contains(name.to_bytes())
            });
            bound
                .entry(name)
                .and_modify(|only| *only = None)
                .or_insert((!own).then_some(row));
        }
    }
    for (local, path) in imports {
        let (name, path) = (ffi_output::c_str(local), ffi_output::c_str(path));
        // SAFETY: The context and its arena are live and copy both names. The
        // registry outlives the run.
        unsafe {
            let function = registry.map_or(ptr::null(), |registry| {
                cbm_registry_lookup_func(registry, path)
            });
            if !function.is_null()
                && !cbm_rust_expr_function(function).receiver.is_null()
            {
                continue;
            }
            match bound.get_mut(local) {
                None => rust_lsp_add_use(ctx, name, path),
                Some(only) => {
                    // The first path for a name wins.
                    if let Some(registry) = registry
                        && let Some(row) = only.take()
                    {
                        let slot = (*table.module_paths).add(row);
                        if cbm_registry_lookup_type(registry, *slot).is_null()
                            && cbm_registry_lookup_func(registry, *slot)
                                .is_null()
                        {
                            ffi_output::write(
                                slot,
                                cbm_arena_strdup(table.arena, path),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// # Safety
/// A non-null context is live and extends its table exclusively. A non-null
/// module name is NUL-terminated and stays live through the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn rust_lsp_add_glob(ctx: *mut c_void, module: *const c_char) {
    if ctx.is_null() || module.is_null() {
        return;
    }
    // SAFETY: The native context lends its initialized import table fields.
    unsafe {
        let table = cbm_rust_import_table(ctx);
        let count = *table.glob_count;
        let Some(next) = count.checked_add(1) else {
            return;
        };
        let index = count as usize;
        if index.is_multiple_of(16) {
            let modules =
                grow_names(table.arena, *table.glob_modules, index, 16);
            if modules.is_null() {
                return;
            }
            ffi_output::write(table.glob_modules, modules);
        }
        ffi_output::write(
            (*table.glob_modules).add(index),
            cbm_arena_strdup(table.arena, module),
        );
        ffi_output::write(table.glob_count, next);
    }
}

fn skip_spaces(mut text: &[u8]) -> &[u8] {
    while let Some(rest) = text.strip_prefix(b" ") {
        text = rest;
    }
    text
}

fn split_alias(text: &[u8]) -> (&[u8], &[u8]) {
    if let Some(index) = text.windows(4).position(|part| part == b" as ") {
        (&text[..index], skip_spaces(&text[index + 4..]))
    } else {
        (text, leaf(text))
    }
}

/// The file's module and how many inline modules a `use` is inside.
#[derive(Clone, Copy)]
struct Place<'a> {
    module: &'a [u8],
    depth: usize,
}

impl Place<'_> {
    /// `super::Cart` in an inline module is `Cart` of this file. The graph
    /// names every definition of a file after the file's module.
    fn own_name(self, target: &[u8]) -> Option<Vec<u8>> {
        let mut rest = target;
        for _ in 0..self.depth {
            let Some(next) = rest.strip_prefix(b"super::") else {
                break;
            };
            rest = next.trim_ascii_start();
        }
        let own = rest.len() < target.len()
            && !rest.starts_with(b"super::")
            && !self.module.is_empty();
        own.then(|| [self.module, b".", rest].concat())
    }
}

/// # Safety
/// The caller lends a live context and arena. The names contain no NUL.
unsafe fn add_use(
    ctx: *mut c_void,
    place: Place<'_>,
    alias: &[u8],
    target: &[u8],
) {
    let alias = CString::new(alias).expect("alias comes from C string text");
    let target = place.own_name(target).unwrap_or_else(|| target.to_vec());
    let target = CString::new(target).expect("target comes from C string text");
    // SAFETY: The context copies both names before the C strings are dropped.
    unsafe {
        rust_lsp_add_use(
            ctx,
            ffi_output::c_str(&alias),
            ffi_output::c_str(&target),
        );
    }
}

/// # Safety
/// The context owns the live arena and copies entries as they are added.
unsafe fn collect_declaration(
    ctx: *mut c_void,
    arena: *mut c_void,
    place: Place<'_>,
    text: &[u8],
) {
    // The names become C strings, so stop at the first NUL byte.
    let end = text
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(text.len());
    let text = &text[..end];

    if let Some(module) = text.strip_suffix(b"::*") {
        let module =
            CString::new(module).expect("module comes from C string text");
        // SAFETY: The normalized result lives in the arena or borrows module.
        unsafe {
            let module =
                cbm_rust_path_normalize(arena, ffi_output::c_str(&module));
            rust_lsp_add_glob(ctx, module);
        }
    } else if let Some(list) = text.strip_suffix(b"}") {
        let Some(open) = list.iter().position(|&byte| byte == b'{') else {
            return;
        };
        let mut prefix = &list[..open];
        while let Some(rest) = prefix.strip_suffix(b"::") {
            prefix = rest;
        }
        for item in list[open + 1..].split(|&byte| byte == b',') {
            let item = item.trim_ascii();
            if item.is_empty() {
                continue;
            }
            let (path, alias) = split_alias(item);
            // SAFETY: The names borrow NUL-free declaration text.
            unsafe {
                if path == b"self" {
                    add_use(ctx, place, alias, prefix);
                } else {
                    let mut target =
                        Vec::with_capacity(prefix.len() + 2 + path.len());
                    target.extend_from_slice(prefix);
                    target.extend_from_slice(b"::");
                    target.extend_from_slice(path);
                    add_use(ctx, place, alias, &target);
                }
            }
        }
    } else {
        let (path, alias) = split_alias(text);
        // SAFETY: The names borrow NUL-free declaration text.
        unsafe { add_use(ctx, place, alias, path) };
    }
}

/// # Safety
/// The caller lends a live resolver context, its arena and source buffer,
/// and a root node borrowed from the matching live tree.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_collect_uses(
    ctx: *mut c_void,
    arena: *mut c_void,
    source: *const u8,
    len: c_int,
    root: &RawNode,
) {
    let Ok(len) = usize::try_from(len) else {
        return;
    };
    if root.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The tree and source are borrowed for this call.
    let (root, source) = unsafe {
        (
            BorrowedNode::from_root(root),
            slice::from_raw_parts(source, len),
        )
    };
    // SAFETY: The live context owns its current scope.
    let table = unsafe { cbm_rust_import_table(ctx) };
    let current = table.scope;
    let module = if table.module.is_null() {
        b"".as_slice()
    } else {
        // SAFETY: The context lends its terminated module name.
        unsafe { CStr::from_ptr(table.module) }.to_bytes()
    };
    let mut pending = vec![(root, ptr::null(), 0)];
    while let Some((node, scope, depth)) = pending.pop() {
        match node.kind().to_bytes() {
            b"use_declaration" => {
                // The argument leaves out `pub`, `use` and the semicolon.
                if let Some(text) = node
                    .field(c"argument")
                    .and_then(|argument| argument.text(source))
                {
                    // SAFETY: The context and its arena are live.
                    unsafe {
                        ffi_output::write(current, scope);
                        let place = Place { module, depth };
                        collect_declaration(ctx, arena, place, text);
                    }
                }
            }
            // Push in source order so the stack visits siblings in reverse.
            b"mod_item" => {
                let scope = node.as_raw().identity();
                pending.extend(
                    node.children().map(|child| (child, scope, depth + 1)),
                );
            }
            b"source_file" | b"declaration_list" => {
                pending
                    .extend(node.children().map(|child| (child, scope, depth)));
            }
            _ => {}
        }
    }
    // SAFETY: The file itself is the scope again.
    unsafe { ffi_output::write(current, ptr::null()) };
}
