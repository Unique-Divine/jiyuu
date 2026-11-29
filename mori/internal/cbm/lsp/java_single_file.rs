//! Run the Java resolver's passes over one extracted file.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::null;

use crate::java_fields::cbm_java_populate_fields;
use crate::java_signature_patch::cbm_java_patch_signatures;
use crate::java_type_node::JavaContext;
use crate::java_walk::{
    ImportKind, WalkView, cbm_java_walk_file, is_local_class,
    java_lsp_add_import,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry};

#[repr(C)]
struct FileView<'a> {
    registry: *mut TypeRegistry,
    result: *const c_void,
    scratch: *mut Arena,
    tail_arena: *mut *mut Arena,
    func_names: *mut *const *const c_char,
    func_name_count: *mut c_int,
    walk: &'a WalkView,
    import_count: c_int,
}

#[repr(C)]
struct Import {
    local: *const c_char,
    target: *const c_char,
}

unsafe extern "C" {
    fn cbm_java_file_import(result: *const c_void, index: c_int) -> Import;
    fn java_lsp_register_file_defs(
        ctx: *mut JavaContext,
        registry: *mut TypeRegistry,
        result: *const c_void,
    );
    fn cbm_java_index_file_functions(
        ctx: *mut JavaContext,
        registry: *const TypeRegistry,
        scratch: *mut Arena,
    );
}

/// # Safety
///
/// C lends the file result, source tree, initialized context and registry,
/// and scratch arena for this call. The raw slots belong to those objects.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_run_single_file(
    ctx: *mut JavaContext,
    view: &FileView<'_>,
    root: &RawNode,
) {
    // SAFETY: Every import index is in range. All strings, context slots,
    // and tree nodes stay live until the native caller destroys scratch.
    unsafe {
        // Import extraction can supply type aliases before the AST walk
        // classifies static and on-demand imports.
        for i in 0..view.import_count {
            let import = cbm_java_file_import(view.result, i);
            if !import.local.is_null() && !import.target.is_null() {
                java_lsp_add_import(
                    ctx,
                    import.local,
                    import.target,
                    ImportKind::Type as c_int,
                );
            }
        }

        *view.tail_arena = view.scratch;
        java_lsp_register_file_defs(ctx, view.registry, view.result);
        cbm_java_index_file_functions(ctx, view.registry, view.scratch);

        let walk = view.walk;
        let root = (!root.is_null()).then_some(root);
        if let Some(root) = root {
            for class in BorrowedNode::from_root(root).named_children() {
                if is_local_class(class.kind()) {
                    cbm_java_populate_fields(
                        ctx,
                        view.registry,
                        walk.arena,
                        walk.class,
                        walk.module_qn,
                        class.as_raw(),
                    );
                    cbm_java_patch_signatures(
                        ctx,
                        view.registry,
                        walk.arena,
                        walk.class,
                        walk.module_qn,
                        class.as_raw(),
                    );
                }
            }
        }
        *view.func_names = null();
        *view.func_name_count = 0;

        if let Some(root) = root {
            cbm_java_walk_file(ctx, walk, root);
        }
    }
}
