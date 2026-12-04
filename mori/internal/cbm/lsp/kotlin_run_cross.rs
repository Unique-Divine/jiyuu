//! Run the Kotlin resolver with project-wide definitions and pipeline imports.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{mem::MaybeUninit, ptr};

use crate::ffi_output;
use crate::kotlin_cross_def::{
    cbm_kotlin_cross_def_at, cbm_kotlin_register_lsp_defs,
};
use crate::kotlin_import_binding::{UNKNOWN, kotlin_lsp_add_import};
use crate::kotlin_run_file::{
    project_prefix, tree_sitter_kotlin, ts_tree_root_node,
};
use crate::kotlin_type_node::KotlinContext;
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get, cbm_ht_set,
};
use crate::native_parser::{
    RawParser, RawTree, ts_parser_delete, ts_parser_new, ts_parser_set_language,
    ts_tree_delete,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_finalize_into,
};

type Name = *const c_char;

#[repr(C)]
struct CrossRun {
    arena: *mut Arena,
    index_arena: *mut Arena,
    registry: *mut TypeRegistry,
    overlay: *mut TypeRegistry,
    context: *mut KotlinContext,
    source: Name,
    module: Name,
    defs: *const c_void,
    import_names: *const Name,
    import_qns: *const Name,
    cached: *mut RawTree,
    out: *mut c_void,
    source_len: c_int,
    def_count: c_int,
    import_count: c_int,
}

unsafe extern "C" {
    fn cbm_arena_init(arena: *mut Arena);
    fn cbm_arena_destroy(arena: *mut Arena);
    fn cbm_registry_init(registry: *mut TypeRegistry, arena: *mut Arena);
    fn cbm_kotlin_stdlib_register(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
    );
    fn cbm_kotlin_parse_cross_tree(
        parser: *mut RawParser,
        source: Name,
        len: u32,
    ) -> *mut RawTree;
    fn cbm_kotlin_init_cross_context(
        run: &CrossRun,
        module: Name,
        project: Name,
        fields: *const HashTable,
    );
    fn cbm_kotlin_walk_cross_context(
        ctx: *mut KotlinContext,
        root: &RawNode,
        short_names: *const HashTable,
    );
}

impl CrossRun {
    // Cached trees belong to the caller. New trees use the engine's source parser.
    unsafe fn parse(&self) -> *mut RawTree {
        // SAFETY: The source buffer spans source_len bytes and the language is static.
        unsafe {
            let parser = ts_parser_new();
            if parser.is_null() {
                return ptr::null_mut();
            }
            ts_parser_set_language(parser, tree_sitter_kotlin());
            let tree = cbm_kotlin_parse_cross_tree(
                parser,
                self.source,
                self.source_len as u32,
            );
            ts_parser_delete(parser);
            tree
        }
    }

    // Different QNs for a short name leave an empty entry for ambiguous lookups.
    unsafe fn type_short_names(&self) -> *mut HashTable {
        // SAFETY: The definitions and their strings stay live until after the walk.
        unsafe {
            let map = cbm_ht_create(64);
            if map.is_null() {
                return map;
            }
            for index in 0..self.def_count {
                let def = cbm_kotlin_cross_def_at(self.defs, index);
                if def.qualified.is_null()
                    || def.name.is_null()
                    || def.label.is_null()
                    || !matches!(
                        CStr::from_ptr(def.label).to_bytes(),
                        b"Class" | b"Interface" | b"Enum" | b"Type"
                    )
                {
                    continue;
                }
                let previous = cbm_ht_get(map, def.name).cast::<c_char>();
                if previous.is_null() {
                    cbm_ht_set(map, def.name, def.qualified.cast_mut().cast());
                } else if CStr::from_ptr(previous)
                    != CStr::from_ptr(def.qualified)
                {
                    cbm_ht_set(
                        map,
                        def.name,
                        ffi_output::c_str(c"").cast_mut().cast(),
                    );
                }
            }
            map
        }
    }

    unsafe fn bind_imports(&self) {
        if self.import_names.is_null() || self.import_qns.is_null() {
            return;
        }
        // SAFETY: The context is initialized and the arrays have import_count slots.
        unsafe {
            for index in 0..self.import_count {
                let local = *self.import_names.add(index as usize);
                let target = *self.import_qns.add(index as usize);
                if !local.is_null() && !target.is_null() {
                    kotlin_lsp_add_import(
                        self.context.cast(),
                        local,
                        target,
                        UNKNOWN,
                    );
                }
            }
        }
    }
}

/// # Safety
///
/// The caller lends stack storage for both registries, the index arena and
/// context, and live source, definition, and import buffers through their
/// respective lengths. The cached tree, when present, belongs to the source.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_run_cross(run: &CrossRun) {
    // SAFETY: All buffers and native storage meet the contract above.
    unsafe {
        cbm_registry_init(run.registry, run.arena);
        cbm_kotlin_stdlib_register(run.registry, run.arena);
        let mut fields = MaybeUninit::uninit();
        cbm_kotlin_register_lsp_defs(
            run.arena,
            run.registry,
            run.defs,
            run.def_count,
            fields.as_mut_ptr(),
        );
        let fields = fields.assume_init();
        cbm_arena_init(run.index_arena);
        cbm_registry_finalize_into(run.registry, run.index_arena);

        let owns_tree = run.cached.is_null();
        let tree = if owns_tree { run.parse() } else { run.cached };
        let short_names = if tree.is_null() {
            ptr::null_mut()
        } else {
            let root = ts_tree_root_node(tree);
            let module = if run.module.is_null() {
                ffi_output::c_str(c"")
            } else {
                run.module
            };
            let project = project_prefix(run.arena, module);
            cbm_kotlin_init_cross_context(run, module, project, fields);
            let short_names = run.type_short_names();
            run.bind_imports();
            cbm_kotlin_walk_cross_context(run.context, &root, short_names);
            short_names
        };

        cbm_arena_destroy(run.index_arena);
        cbm_ht_free(short_names);
        cbm_ht_free(fields);
        if owns_tree && !tree.is_null() {
            ts_tree_delete(tree);
        }
    }
}
