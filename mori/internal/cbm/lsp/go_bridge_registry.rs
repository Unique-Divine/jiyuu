//! Build and refine the native registry before walking a Go file.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};

use crate::go_eval::native::{
    Type, TypeView, cbm_go_eval_copy_name, cbm_type_unknown, view_type,
};
use crate::go_registry_ast as ast;
use crate::go_registry_defs as defs;
use crate::go_registry_generics as generics;
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get, cbm_ht_set,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_registry_lookup_type,
};

use super::ffi::*;
use super::{File, go_type_make};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Local = 0,
    Filtered = 1,
    Project = 2,
}

pub(super) unsafe fn init_file_registry(
    reg: *mut TypeRegistry,
    arena: *mut Arena,
) {
    static STDLIB: AtomicPtr<TypeRegistry> = AtomicPtr::new(null_mut());

    // SAFETY: The caller supplies writable stack storage. The process-wide
    // fallback is sealed before publication. Only a losing builder frees its copy.
    unsafe {
        cbm_registry_init(reg, arena);
        let mut shared = STDLIB.load(Ordering::Acquire);
        if shared.is_null() {
            let mut storage = null_mut();
            let built = mori_go_bridge_stdlib_new(&mut storage);
            if !built.is_null() {
                cbm_registry_init(built, storage);
                cbm_go_stdlib_register(built, storage);
                cbm_registry_finalize(built);
                mori_go_bridge_registry_seal(built);
                shared = match STDLIB.compare_exchange(
                    null_mut(),
                    built,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => built,
                    Err(winner) => {
                        mori_go_bridge_stdlib_free(built);
                        winner
                    }
                };
            }
        }
        if shared.is_null() {
            cbm_go_stdlib_register(reg, arena);
        } else {
            mori_go_bridge_registry_fallback(reg, shared);
        }
    }
}

// Keys borrow arena-owned QNs, which stay put when native row arrays grow.
struct FirstRows {
    reg: *mut TypeRegistry,
    functions: bool,
    rows: Option<*mut HashTable>,
}

impl FirstRows {
    fn new(reg: *mut TypeRegistry, functions: bool) -> Self {
        Self {
            reg,
            functions,
            rows: Some(null_mut()),
        }
    }

    unsafe fn populate(&mut self) {
        // SAFETY: This registry is owned by the current file or project builder.
        for row in
            0..unsafe { mori_go_bridge_registry_count(self.reg, self.functions) }
        {
            unsafe { self.note(row) };
        }
    }

    unsafe fn note(&mut self, row: c_int) {
        let Some(rows) = &mut self.rows else { return };
        // SAFETY: The caller passes an occupied row with an arena-owned name.
        let name = unsafe {
            mori_go_bridge_registry_name(self.reg, self.functions, row)
        };
        if name.is_null() {
            return;
        }
        // SAFETY: The table borrows stable C strings from the registry.
        // Values encode row + 1 so a null value still means a missing key.
        unsafe {
            mori_go_bridge_work();
            if rows.is_null() {
                *rows = cbm_ht_create(0);
            }
            if cbm_ht_get(*rows, name).is_null() {
                let value =
                    ptr::without_provenance_mut::<c_void>(row as usize + 1);
                cbm_ht_set(*rows, name, value);
                if cbm_ht_get(*rows, name).is_null() {
                    cbm_ht_free(*rows);
                    self.rows = None;
                }
            }
        }
    }

    unsafe fn first(&self, name: *const c_char) -> c_int {
        // SAFETY: The caller borrows a NUL-terminated lookup key.
        unsafe {
            mori_go_bridge_work();
            if name.is_null() {
                return -1;
            }
            if let Some(rows) = self.rows {
                let value = cbm_ht_get(rows, name).addr();
                return (value as c_int).wrapping_sub(1);
            }
            let name = CStr::from_ptr(name);
            for row in 0..mori_go_bridge_registry_count(self.reg, self.functions)
            {
                mori_go_bridge_work();
                let qn =
                    mori_go_bridge_registry_name(self.reg, self.functions, row);
                if !qn.is_null() && CStr::from_ptr(qn) == name {
                    return row;
                }
            }
            -1
        }
    }
}

impl Drop for FirstRows {
    fn drop(&mut self) {
        if let Some(rows) = self.rows {
            // SAFETY: The table, if allocated, is owned by this builder.
            unsafe { cbm_ht_free(rows) };
        }
    }
}

struct Registry<'a> {
    file: &'a mut File,
    reg: *mut TypeRegistry,
    types: FirstRows,
    definitions: *const c_void,
    mode: Mode,
}

impl Registry<'_> {
    unsafe fn add_type(&mut self, row: &defs::TypeInput) {
        // SAFETY: The row borrows live names. Any lists copied here are
        // terminated and owned by the same arena as the registry.
        unsafe {
            let arena = self.file.arena;
            let embeds = copy_list(arena, row.embeds, row.embed_count);
            let methods = copy_list(arena, row.methods, row.method_count);
            let index = mori_go_bridge_add_type(
                self.reg,
                row.qualified,
                row.name,
                row.alias_of,
                embeds,
                methods,
                row.interface,
            );
            if index >= 0 {
                self.types.note(index);
            }
        }
    }

    unsafe fn fields(
        &self,
        row: c_int,
        names: Names,
        types: Types,
        count: usize,
    ) {
        // SAFETY: Both parallel lists are borrowed from the same field batch.
        unsafe {
            let names = copy_terminated(self.file.arena, names, count);
            let types = copy_terminated(self.file.arena, types, count);
            if !names.is_null() && !types.is_null() {
                mori_go_bridge_set_fields(self.reg, row, names, types);
            }
        }
    }
}

unsafe fn copy_terminated<T>(
    arena: *mut Arena,
    entries: *const *const T,
    count: usize,
) -> *const *const T {
    // SAFETY: The caller lends count initialized pointers. The arena retains the copy.
    unsafe {
        let size = (count + 1) * size_of::<*const T>();
        let copy = cbm_arena_alloc(arena, size).cast::<*const T>();
        if !copy.is_null() {
            if count != 0 {
                ptr::copy_nonoverlapping(entries, copy, count);
            }
            copy.add(count).write(null());
            cbm_ffi_mark_written(copy.cast(), size);
        }
        copy
    }
}

unsafe fn copy_list<T>(
    arena: *mut Arena,
    entries: *const *const T,
    count: usize,
) -> *const *const T {
    if count == 0 {
        null()
    } else {
        // SAFETY: A nonempty list has exactly count live entries.
        unsafe { copy_terminated(arena, entries, count) }
    }
}

unsafe extern "C" fn read_def(
    context: *mut c_void,
    row: usize,
    out: *mut defs::Definition,
) -> bool {
    // SAFETY: The registrar only calls this with an in-range source row.
    unsafe {
        let ctx = &*context.cast::<Registry<'_>>();
        mori_go_bridge_read_definition(
            ctx.definitions,
            ctx.mode as u32,
            row,
            out,
        )
    }
}

unsafe extern "C" fn has_type(
    context: *mut c_void,
    name: *const c_char,
) -> bool {
    // SAFETY: The lookup key and registry chain live through registration.
    unsafe {
        let ctx = &*context.cast::<Registry<'_>>();
        ctx.types.first(name) >= 0
            || !cbm_registry_lookup_type(
                mori_go_bridge_get_fallback(ctx.reg),
                name,
            )
            .is_null()
    }
}

unsafe extern "C" fn add_type(
    context: *mut c_void,
    row: *const defs::TypeInput,
) {
    // SAFETY: The registrar lends one complete type row.
    unsafe { (&mut *context.cast::<Registry<'_>>()).add_type(&*row) }
}

unsafe extern "C" fn def_fields(
    context: *mut c_void,
    name: *const c_char,
    names: Names,
    types: Types,
    count: usize,
) {
    // SAFETY: The registrar lends live field lists and the QN of their owner.
    unsafe {
        let ctx = &*context.cast::<Registry<'_>>();
        let row = ctx.types.first(name);
        if row >= 0 {
            ctx.fields(row, names, types, count);
        }
    }
}

unsafe extern "C" fn add_function(
    context: *mut c_void,
    row: *const defs::FunctionInput,
) {
    // SAFETY: The registrar lends the function row with borrowed argument lists.
    unsafe {
        let ctx = &*context.cast::<Registry<'_>>();
        let row = &*row;
        let arena = ctx.file.arena;
        let parameters = copy_list(arena, row.parameters, row.parameter_count);
        let returns = copy_list(arena, row.returns, row.return_count);
        let signature = cbm_type_func(
            arena.cast(),
            row.parameter_names,
            parameters,
            returns,
        );
        mori_go_bridge_add_function(
            ctx.reg,
            row.qualified,
            row.name,
            row.receiver,
            signature,
        );
    }
}

unsafe extern "C" fn ast_name(
    context: *mut c_void,
    data: *const u8,
    len: usize,
) -> *const c_char {
    // SAFETY: The AST supplies a live span and the arena copies it.
    unsafe {
        cbm_go_eval_copy_name(
            (*context.cast::<Registry<'_>>()).file.arena.cast(),
            data,
            len,
        )
    }
}

unsafe extern "C" fn find_type(
    context: *mut c_void,
    name: *const c_char,
) -> c_int {
    // SAFETY: Both the registry and name are live while refining the AST.
    unsafe { (*context.cast::<Registry<'_>>()).types.first(name) }
}

unsafe extern "C" fn ast_alias(
    context: *mut c_void,
    row: c_int,
    name: *const c_char,
    qn: *const c_char,
    target: *const c_char,
) {
    // SAFETY: The AST refines a private registry and supplies arena-owned names.
    unsafe {
        let ctx = &mut *context.cast::<Registry<'_>>();
        if row >= 0 {
            mori_go_bridge_set_alias(ctx.reg, row, target);
        } else {
            ctx.add_type(&defs::TypeInput {
                qualified: qn,
                name,
                alias_of: target,
                embeds: null(),
                embed_count: 0,
                methods: null(),
                method_count: 0,
                interface: false,
            });
        }
    }
}

unsafe extern "C" fn ast_names(
    context: *mut c_void,
    row: c_int,
    kind: ast::NameRows,
    names: Names,
    count: usize,
) {
    // SAFETY: The AST lends live names and an occupied type row.
    unsafe {
        let ctx = &*context.cast::<Registry<'_>>();
        let copy = copy_terminated(ctx.file.arena, names, count);
        if !copy.is_null() {
            match kind {
                ast::NameRows::Embeds => {
                    mori_go_bridge_set_embeds(ctx.reg, row, copy)
                }
                ast::NameRows::Methods => {
                    mori_go_bridge_set_methods(ctx.reg, row, copy)
                }
            }
        }
    }
}

unsafe extern "C" fn ast_fields(
    context: *mut c_void,
    row: c_int,
    names: Names,
    types: *const *const c_void,
    count: usize,
) {
    // SAFETY: The AST lends both lists through the callback.
    unsafe {
        (*context.cast::<Registry<'_>>()).fields(row, names, types.cast(), count)
    }
}

unsafe extern "C" fn ast_parse(
    context: *mut c_void,
    node: *const RawNode,
) -> *const c_void {
    // SAFETY: The node borrows the same live tree as the file.
    unsafe {
        (&mut *context.cast::<Registry<'_>>())
            .file
            .parse_type(*node)
            .cast()
    }
}

pub(super) unsafe fn build(
    file: &mut File,
    reg: *mut TypeRegistry,
    root: RawNode,
    definitions: *const c_void,
    count: c_int,
    mode: Mode,
) {
    static DEFS: defs::Operations = defs::Operations {
        read: read_def,
        has_type,
        add_type,
        fields: def_fields,
        add_function,
    };
    static AST: ast::RegistryOps = ast::RegistryOps {
        name: ast_name,
        find_type,
        alias: ast_alias,
        names: ast_names,
        fields: ast_fields,
        parse_type: ast_parse,
    };
    let mut ctx = Registry {
        file,
        reg,
        types: FirstRows::new(reg, false),
        definitions,
        mode,
    };
    // SAFETY: An owned registry and the borrowed inputs stay live until the
    // registrar and AST refinement complete.
    unsafe {
        if !definitions.is_null() && count > 0 {
            ctx.types.populate();
            let arena = ctx.file.arena.cast();
            let package = ctx.file.package;
            defs::mori_go_register_definitions(
                ptr::from_mut(&mut ctx).cast(),
                arena,
                &DEFS,
                count as usize,
                package,
                mode as u32,
            );
        }
        if ctx.file.has_source(root) {
            ast::mori_go_refine_registry_ast(&ast::Input {
                root,
                source: ctx.file.source.cast(),
                source_len: ctx.file.len as usize,
                package: ctx.file.package,
                ops: &AST,
                refine_interfaces: mode == Mode::Local,
                context: ptr::from_mut(&mut ctx).cast(),
            });
        }
    }
}

struct GenericRegistry<'a> {
    file: &'a mut File,
    reg: *mut TypeRegistry,
    functions: Option<FirstRows>,
}

unsafe extern "C" fn generic_find(
    context: *mut c_void,
    name: *const c_char,
) -> generics::Function {
    // SAFETY: The private registry's function array remains in registration
    // order during refinement. Refine only the first function with this QN.
    unsafe {
        let ctx = &mut *context.cast::<GenericRegistry<'_>>();
        let rows = ctx.functions.get_or_insert_with(|| {
            let mut first = FirstRows::new(ctx.reg, true);
            first.populate();
            first
        });
        let row = rows.first(name);
        let signature = if row < 0 {
            null()
        } else {
            mori_go_bridge_signature(ctx.reg, row)
        };
        generics::Function { row, signature }
    }
}

unsafe extern "C" fn generic_parse(
    context: *mut c_void,
    node: *const RawNode,
    params: Names,
    count: usize,
) -> Type {
    const MAX_TYPE_PARAMS: usize = 15;
    // SAFETY: The callback borrows the parameter names, tree, and source.
    unsafe {
        if count > MAX_TYPE_PARAMS {
            return cbm_type_unknown();
        }
        let mut names = [null(); MAX_TYPE_PARAMS + 1];
        if count != 0 {
            ptr::copy_nonoverlapping(params, names.as_mut_ptr(), count);
        }
        let file = &mut *(*context.cast::<GenericRegistry<'_>>()).file;
        super::go_types_native::mori_go_parse_type(
            *node,
            file.source_bytes(),
            file.package,
            ptr::from_mut(file).cast(),
            None,
            names.as_ptr(),
            go_type_make,
        )
        .cast()
    }
}

unsafe extern "C" fn generic_set(
    context: *mut c_void,
    row: c_int,
    replacement: *const generics::Replacement,
) {
    // SAFETY: The replacement borrows live fields for this occupied function row.
    unsafe {
        let ctx = &*context.cast::<GenericRegistry<'_>>();
        let refined = &*replacement;
        let arena = ctx.file.arena;
        let names = copy_terminated(arena, refined.names, refined.name_count);
        if !names.is_null() {
            mori_go_bridge_set_generics(ctx.reg, row, names);
        }
        let TypeView::Function(sig) =
            view_type(mori_go_bridge_signature(ctx.reg, row))
        else {
            return;
        };
        if refined.params.is_null() && refined.returns.is_null() {
            return;
        }
        let mut params = sig.params;
        let mut returns = sig.returns;
        if !refined.params.is_null() {
            let copy = copy_list(arena, refined.params, refined.param_count);
            if !copy.is_null() {
                params = copy;
            }
        }
        if !refined.returns.is_null() {
            let copy = copy_list(arena, refined.returns, refined.return_count);
            if !copy.is_null() {
                returns = copy;
            }
        }
        let replacement =
            cbm_type_func(arena.cast(), sig.param_names, params, returns);
        if matches!(view_type(replacement), TypeView::Function(_)) {
            mori_go_bridge_set_signature(ctx.reg, row, replacement);
        }
    }
}

pub(super) unsafe fn refine_generics(
    file: &mut File,
    reg: *mut TypeRegistry,
    root: RawNode,
) {
    static OPS: generics::Operations = generics::Operations {
        find: generic_find,
        parse: generic_parse,
        set: generic_set,
    };
    if !file.has_source(root) {
        return;
    }
    let mut ctx = GenericRegistry {
        file,
        reg,
        functions: None,
    };
    let input = generics::Input {
        root,
        source: ctx.file.source.cast(),
        source_len: ctx.file.len as usize,
        module: ctx.file.package,
        arena: ctx.file.arena.cast(),
        context: ptr::from_mut(&mut ctx).cast(),
        ops: &OPS,
    };
    // SAFETY: The private registry and file inputs live throughout refinement.
    unsafe { generics::mori_go_refine_generics(&input) };
}
