//! Run the PHP LSP in the same phases used by the native entry points.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use crate::native_parser::{
    RawParser, RawTree, ts_parser_delete, ts_tree_delete,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, TypeRegistry};
use crate::php_file_walk::{
    cbm_php_collect_file_declarations, cbm_php_process_file,
};
use crate::php_import_bindings::{
    cbm_php_bind_pipeline_imports, cbm_php_collect_external_uses,
};
use crate::php_registry_seed::{
    cbm_php_register_local_defs_rust, cbm_php_register_lsp_defs_rust,
    cbm_registry_finalize_into,
};
use crate::php_resolver::native::PhpContext;
use crate::php_use_table::{CLASS, php_lsp_add_use};

unsafe extern "C" {
    pub(crate) fn cbm_arena_init(arena: *mut Arena);
    pub(crate) fn cbm_arena_destroy(arena: *mut Arena);
    fn cbm_registry_init(reg: *mut TypeRegistry, arena: *mut Arena);
    fn cbm_php_stdlib_register(reg: *mut TypeRegistry, arena: *mut Arena);
    fn cbm_php_set_first_registered(reg: *mut TypeRegistry);
    fn php_lsp_init(
        ctx: *mut PhpContext,
        arena: *mut Arena,
        source: *const c_char,
        len: c_int,
        reg: *const TypeRegistry,
        module: *const c_char,
        out: *mut c_void,
    );
    fn cbm_php_refine_registry_from_node(
        ctx: *mut PhpContext,
        reg: *mut TypeRegistry,
        root: &RawNode,
    );
    fn cbm_php_reset_ast_uses(ctx: *mut PhpContext, count: c_int);
    fn cbm_php_local_debug(
        ctx: *const PhpContext,
        reg: *const TypeRegistry,
        result: *const c_void,
    );
    fn cbm_php_mask_inline_html(
        arena: *mut Arena,
        source: *const c_char,
        len: c_int,
    ) -> *const c_char;
    fn cbm_php_prepare_cross_tree(
        source: *const c_char,
        len: c_int,
        cached: *mut RawTree,
        parsed: &mut CrossTree,
    ) -> bool;
    fn cbm_php_active_use_count(ctx: *const PhpContext) -> c_int;
}

#[repr(C)]
struct LocalRun {
    arena: *mut Arena,
    index_arena: *mut Arena,
    registry: *mut TypeRegistry,
    context: *mut PhpContext,
    result: *const c_void,
    out: *mut c_void,
    module: *const c_char,
    source: *const c_char,
    len: c_int,
}

/// # Safety
/// C supplies the initialized file arena and extracted result, writable
/// temporary registry and context storage, and the live tree for the source.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_run_local_rust(run: &LocalRun, root: &RawNode) {
    if root.is_null() {
        return;
    }
    unsafe {
        cbm_registry_init(run.registry, run.arena);
        cbm_php_stdlib_register(run.registry, run.arena);
        cbm_php_register_local_defs_rust(
            run.arena,
            run.registry,
            run.result,
            run.module,
        );
        // Index lookups keep the first answer from insertion order.
        cbm_php_set_first_registered(run.registry);
        cbm_arena_init(run.index_arena);
        cbm_registry_finalize_into(run.registry, run.index_arena);
        php_lsp_init(
            run.context,
            run.arena,
            run.source,
            run.len,
            run.registry,
            run.module,
            run.out,
        );
        cbm_php_collect_file_declarations(run.context, root);
        cbm_php_refine_registry_from_node(run.context, run.registry, root);
        cbm_php_reset_ast_uses(run.context, 0);

        // Trait flattening appends rows during refinement. Rebuild the index
        // before walking calls so it retains registration-order answers.
        cbm_registry_finalize_into(run.registry, run.index_arena);
        cbm_php_process_file(run.context, root);
        cbm_php_local_debug(run.context, run.registry, run.result);
        cbm_arena_destroy(run.index_arena);
    }
}

#[repr(C)]
struct CrossTree {
    parser: *mut RawParser,
    tree: *mut RawTree,
    root: RawNode,
}

impl Drop for CrossTree {
    fn drop(&mut self) {
        // A cached tree is borrowed. A parser exists only when we own its tree.
        if !self.parser.is_null() {
            unsafe {
                if !self.tree.is_null() {
                    ts_tree_delete(self.tree);
                }
                ts_parser_delete(self.parser);
            }
        }
    }
}

#[repr(C)]
struct CrossRun {
    arena: *mut Arena,
    index_arena: *mut Arena,
    registry: *mut TypeRegistry,
    context: *mut PhpContext,
    source: *const c_char,
    len: c_int,
    module: *const c_char,
    defs: *const c_void,
    def_count: c_int,
    import_names: *const *const c_char,
    import_qns: *const *const c_char,
    import_count: c_int,
    cached: *mut RawTree,
    out: *mut c_void,
    bindings: *const c_void,
}

impl CrossRun {
    fn bind_imports(&self) {
        if unsafe {
            cbm_php_bind_pipeline_imports(
                self.context,
                self.arena,
                self.bindings,
                self.defs,
                self.def_count,
            )
        } || self.import_names.is_null()
            || self.import_qns.is_null()
        {
            return;
        }
        for i in 0..self.import_count.max(0) as usize {
            let name = unsafe { *self.import_names.add(i) };
            let qn = unsafe { *self.import_qns.add(i) };
            if !name.is_null() && !qn.is_null() {
                unsafe { php_lsp_add_use(self.context, name, qn, CLASS) };
            }
        }
    }
}

/// # Safety
/// The caller lends the native storage, source, definitions, and import arrays
/// through their respective counts. The optional cached tree borrows the file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_run_cross_rust(run: &CrossRun) {
    if run.arena.is_null()
        || run.source.is_null()
        || run.len <= 0
        || run.out.is_null()
    {
        return;
    }
    let source =
        unsafe { cbm_php_mask_inline_html(run.arena, run.source, run.len) };
    let mut parsed = CrossTree {
        parser: ptr::null_mut(),
        tree: ptr::null_mut(),
        root: RawNode::NULL,
    };
    if !unsafe {
        cbm_php_prepare_cross_tree(source, run.len, run.cached, &mut parsed)
    } {
        return;
    }
    unsafe {
        cbm_registry_init(run.registry, run.arena);
        cbm_php_stdlib_register(run.registry, run.arena);
        cbm_arena_init(run.index_arena);
        cbm_php_register_lsp_defs_rust(
            run.arena,
            run.index_arena,
            run.registry,
            run.defs,
            run.def_count,
        );
        cbm_registry_finalize_into(run.registry, run.index_arena);
        php_lsp_init(
            run.context,
            run.arena,
            source,
            run.len,
            run.registry,
            run.module,
            run.out,
        );
        run.bind_imports();
        let supplied = cbm_php_active_use_count(run.context);
        cbm_php_collect_file_declarations(run.context, &parsed.root);
        cbm_php_collect_external_uses(run.context, run.arena, run.bindings);
        cbm_php_refine_registry_from_node(
            run.context,
            run.registry,
            &parsed.root,
        );
        cbm_php_reset_ast_uses(run.context, supplied);
        cbm_php_process_file(run.context, &parsed.root);
        cbm_arena_destroy(run.index_arena);
    }
}
