//! Resolve one Java file against the shared JVM registry.

use std::ffi::{c_char, c_int, c_void};

use crate::java_type_node::JavaContext;
use crate::java_walk::{
    ImportKind, WalkView, cbm_java_walk_file, java_lsp_add_import,
};
use crate::native_parser::{RawTree, ts_tree_delete};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_finalize_into,
};

#[repr(C)]
struct OverlayView<'a> {
    registry: *mut TypeRegistry,
    result: *const c_void,
    scratch: *mut Arena,
    walk: &'a WalkView,
    source: *const c_char,
    cached_tree: *mut RawTree,
    import_names: *const *const c_char,
    import_qns: *const *const c_char,
    source_len: c_int,
    import_count: c_int,
    def_count: c_int,
}

unsafe extern "C" {
    fn java_lsp_register_file_defs(
        ctx: *mut JavaContext,
        registry: *mut TypeRegistry,
        result: *const c_void,
    );
    fn cbm_pxc_count_perfile_defs(defs: u64);
    fn cbm_java_parse_overlay_tree(
        source: *const c_char,
        len: u32,
    ) -> *mut RawTree;
    fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
    fn cbm_arena_destroy(arena: *mut Arena);
}

/// # Safety
/// C lends the initialized context and private registry, the source, and
/// any cached tree for that source. Both import arrays contain
/// `import_count` entries when the count is positive. The call takes
/// responsibility for destroying the scratch arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_run_file_overlay(
    ctx: *mut JavaContext,
    view: &OverlayView<'_>,
) {
    // SAFETY: Registry writes target this file's overlay. The cached tree
    // and import strings stay live through the walk.
    unsafe {
        java_lsp_register_file_defs(ctx, view.registry, view.result);
        cbm_pxc_count_perfile_defs(view.def_count as u64);
        cbm_registry_finalize_into(view.registry, view.scratch);

        let owns_tree = view.cached_tree.is_null();
        let tree = if owns_tree {
            cbm_java_parse_overlay_tree(view.source, view.source_len as u32)
        } else {
            view.cached_tree
        };

        if !tree.is_null() {
            let root = ts_tree_root_node(tree);
            for i in 0..view.import_count as isize {
                let name = *view.import_names.offset(i);
                if name.is_null() {
                    continue;
                }
                let qn = *view.import_qns.offset(i);
                if !qn.is_null() {
                    java_lsp_add_import(
                        ctx,
                        name,
                        qn,
                        ImportKind::Type as c_int,
                    );
                }
            }
            if !root.is_null() {
                cbm_java_walk_file(ctx, view.walk, &root);
            }
        }
        cbm_arena_destroy(view.scratch);
        if owns_tree && !tree.is_null() {
            ts_tree_delete(tree);
        }
    }
}
