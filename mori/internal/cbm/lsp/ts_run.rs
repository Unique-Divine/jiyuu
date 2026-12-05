//! TypeScript driver phases for local files, shared overlays, and per-file fallback.

use std::ffi::{c_char, c_int, c_void};

use crate::native_parser::{
    ParseOptions, RawLanguage, RawTree, cbm_parse_source, ts_parser_delete,
    ts_parser_new, ts_parser_set_language, ts_tree_delete,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_finalize, cbm_registry_finalize_into,
};

type Context = c_void;
type Name = *const c_char;
type Phase = unsafe extern "C" fn(*mut Context, RawNode, *mut TypeRegistry);

#[repr(C)]
struct Run {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    scratch: *mut Arena,
    base: *const TypeRegistry,
    context: *mut Context,
    result: *mut c_void,
    defs: *mut c_void,
    out: *mut c_void,
    source: Name,
    module: Name,
    import_names: *const Name,
    import_qns: *const Name,
    cached_tree: *mut RawTree,
    source_len: c_int,
    def_count: c_int,
    import_count: c_int,
    js: bool,
    jsx: bool,
    dts: bool,
}

#[repr(C)]
struct FileImport {
    name: Name,
    target: Name,
}

#[repr(C)]
struct Operations {
    reset_budget: unsafe extern "C" fn(usize),
    prepare_registry: unsafe extern "C" fn(&Run),
    prepare_local_index: unsafe extern "C" fn(&Run),
    register_local:
        unsafe extern "C" fn(*mut Arena, *mut TypeRegistry, *mut c_void, Name),
    register_cross: unsafe extern "C" fn(
        *mut Arena,
        *mut TypeRegistry,
        *mut c_void,
        c_int,
        Name,
        bool,
    ),
    local_import: unsafe extern "C" fn(*const c_void, c_int) -> FileImport,
    init_context: unsafe extern "C" fn(&Run, bool),
    collect_aliases: unsafe extern "C" fn(*mut Context, RawNode),
    sweep_shapes: Phase,
    refine_signatures: Phase,
    apply_jsdoc: Phase,
    infer_returns: Phase,
    count_full_registry: unsafe extern "C" fn(),
}

unsafe extern "C" {
    fn getenv(name: Name) -> Name;
    fn cbm_arena_destroy(arena: *mut Arena);
    fn tree_sitter_typescript() -> *const RawLanguage;
    fn tree_sitter_tsx() -> *const RawLanguage;
    fn tree_sitter_javascript() -> *const RawLanguage;
    fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
    fn ts_lsp_add_import(context: *mut Context, local: Name, target: Name);
    fn ts_lsp_process_file(context: *mut Context, root: RawNode);
}

struct Tree {
    raw: *mut RawTree,
    owned: bool,
}

impl Drop for Tree {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: Only a freshly parsed tree is owned by this run.
            unsafe { ts_tree_delete(self.raw) };
        }
    }
}

impl Run {
    unsafe fn tree(&self) -> Option<Tree> {
        if !self.cached_tree.is_null() {
            return Some(Tree {
                raw: self.cached_tree,
                owned: false,
            });
        }
        if self.source.is_null() || self.source_len <= 0 {
            return None;
        }
        // SAFETY: The source covers source_len bytes and the grammar is static.
        unsafe {
            let parser = ts_parser_new();
            if parser.is_null() {
                return None;
            }
            let grammar = match (self.js, self.jsx) {
                (true, _) => tree_sitter_javascript(),
                (false, true) => tree_sitter_tsx(),
                (false, false) => tree_sitter_typescript(),
            };
            ts_parser_set_language(parser, grammar);
            let raw = cbm_parse_source(
                parser,
                self.source,
                self.source_len as u32,
                ParseOptions::default(),
            );
            ts_parser_delete(parser);
            (!raw.is_null()).then_some(Tree {
                raw,
                owned: !raw.is_null(),
            })
        }
    }

    unsafe fn resolve(&self, ops: &Operations, root: RawNode, cross: bool) {
        // SAFETY: The run lends its file context, registry, source, and tree.
        // Positive import counts address rows in the supplied import arrays.
        unsafe {
            (ops.init_context)(self, cross);
            for index in 0..self.import_count {
                let import = if !cross {
                    (ops.local_import)(self.result, index)
                } else {
                    if self.import_names.is_null() || self.import_qns.is_null() {
                        break;
                    }
                    let index = index as usize;
                    FileImport {
                        name: *self.import_names.add(index),
                        target: *self.import_qns.add(index),
                    }
                };
                if !import.name.is_null() && !import.target.is_null() {
                    ts_lsp_add_import(self.context, import.name, import.target);
                }
            }
            (ops.collect_aliases)(self.context, root);
            (ops.sweep_shapes)(self.context, root, self.registry);
            (ops.refine_signatures)(self.context, root, self.registry);
            (ops.apply_jsdoc)(self.context, root, self.registry);
            (ops.infer_returns)(self.context, root, self.registry);
            ts_lsp_process_file(self.context, root);
        }
    }
}

/// # Safety
/// The C caller lends valid local-run storage and the tree for this source.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_run_local(
    run: &Run,
    ops: &Operations,
    root: RawNode,
) {
    // SAFETY: The file result, registry, context, and scratch storage stay live.
    unsafe {
        (ops.reset_budget)(run.source_len as usize);
        let disabled = getenv(c"CBM_LSP_DISABLED".as_ptr());
        if !disabled.is_null() && !matches!(*disabled as u8, 0 | b'0') {
            return;
        }
        (ops.prepare_registry)(run);
        crate::ts_stdlib::cbm_ts_stdlib_register(run.registry, run.arena);
        (ops.prepare_local_index)(run);
        (ops.register_local)(run.arena, run.registry, run.result, run.module);
        cbm_registry_finalize_into(run.registry, run.scratch);
        run.resolve(ops, root, false);
        cbm_arena_destroy(run.scratch);
    }
}

/// # Safety
/// The C caller lends valid cross-run storage, definition and import rows,
/// and a cached tree or the file's source buffer.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_run_cross(run: &Run, ops: &Operations) {
    // SAFETY: The registry is private to this file. The base is borrowed.
    unsafe {
        let fallback = run.base.is_null();
        if fallback {
            (ops.count_full_registry)();
        }
        (ops.reset_budget)(run.source_len as usize);
        (ops.prepare_registry)(run);
        if fallback {
            crate::ts_stdlib::cbm_ts_stdlib_register(run.registry, run.arena);
            (ops.register_cross)(
                run.arena,
                run.registry,
                run.defs,
                run.def_count,
                std::ptr::null(),
                false,
            );
        } else if !run.module.is_null() {
            (ops.register_cross)(
                run.arena,
                run.registry,
                run.defs,
                run.def_count,
                run.module,
                false,
            );
        }
        let Some(tree) = run.tree() else {
            return;
        };
        let root = ts_tree_root_node(tree.raw);
        if !root.is_null() {
            cbm_registry_finalize(run.registry);
            run.resolve(ops, root, true);
        }
    }
}
