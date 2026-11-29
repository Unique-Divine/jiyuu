//! Run the PHP LSP in the same phases used by the native entry points.

use std::ffi::{c_char, c_int, c_void};

use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, TypeRegistry};
use crate::php_file_walk::{
    cbm_php_collect_file_declarations, cbm_php_process_file,
};
use crate::php_registry_seed::{
    cbm_php_register_local_defs_rust, cbm_registry_finalize_into,
};
use crate::php_resolver::native::PhpContext;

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
