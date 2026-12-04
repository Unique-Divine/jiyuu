//! Run the Java resolver's passes over one extracted file.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::java_cross_file::{cbm_java_stdlib_register, java_lsp_init};
use crate::java_fields::cbm_java_populate_fields;
use crate::java_signature_patch::cbm_java_patch_signatures;
use crate::java_type_node::{JavaContext, cbm_ffi_mark_written};
use crate::java_walk::{
    ImportKind, cbm_java_walk_file, cbm_java_walk_view, is_local_class,
    java_lsp_add_import,
};
use crate::native_calls::CallArray;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_alloc};

#[repr(C)]
struct FileView {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    result: *const c_void,
    scratch: *mut Arena,
    tail_arena: *mut *mut Arena,
    func_names: *mut *const *const c_char,
    func_name_count: *mut c_int,
    module: *const c_char,
    source: *const c_char,
    out: *mut CallArray,
    source_len: c_int,
    import_count: c_int,
}

#[repr(C)]
struct Import {
    local: *const c_char,
    target: *const c_char,
}

#[repr(C)]
struct FunctionIndex {
    rows_arena: *mut *mut Arena,
    names: *mut *const *const c_char,
    name_count: *mut c_int,
    first_name: *const *const c_char,
    stride: usize,
    count: c_int,
}

impl FunctionIndex {
    /// The native registry must remain live and the index must be in range.
    unsafe fn name(&self, index: usize) -> *const c_char {
        // SAFETY: Each row has a qualified-name slot at this stride.
        unsafe {
            *self
                .first_name
                .cast::<u8>()
                .add(index * self.stride)
                .cast::<*const c_char>()
        }
    }
}

unsafe extern "C" {
    fn cbm_java_file_import(result: *const c_void, index: c_int) -> Import;
    fn java_lsp_register_file_defs(
        ctx: *mut JavaContext,
        registry: *mut TypeRegistry,
        result: *const c_void,
    );
    fn cbm_java_file_function_index(
        ctx: *mut JavaContext,
        registry: *const TypeRegistry,
    ) -> FunctionIndex;
    fn cbm_java_indexed_signature_row(
        ctx: *mut JavaContext,
        qualified: *const c_char,
        previous: c_int,
    ) -> c_int;
    fn cbm_java_count_signature_scan(steps: c_int);
}

/// # Safety
///
/// C lends the context and registry. Their function names outlive the index,
/// which uses the caller's scratch arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_index_file_functions(
    ctx: *mut JavaContext,
    registry: *const TypeRegistry,
    scratch: *mut Arena,
) {
    // SAFETY: C lends the context's index slots and the address and stride of
    // its native function-name fields. Every copied name is in range.
    unsafe {
        let view = cbm_java_file_function_index(ctx, registry);
        *view.rows_arena = scratch;
        *view.names = null();
        *view.name_count = 0;
        if view.count <= 0 {
            return;
        }

        let count = view.count as usize;
        let bytes = count * size_of::<*const c_char>();
        let names = cbm_arena_alloc(scratch, bytes).cast::<*const c_char>();
        if names.is_null() {
            return;
        }
        // Keep registration order and every overload's slot.
        for i in 0..count {
            *names.add(i) = view.name(i);
        }
        cbm_ffi_mark_written(names.cast(), bytes);
        *view.names = names;
        *view.name_count = view.count;
    }
}

/// Find the next own registry row for this name in registration order.
///
/// # Safety
///
/// The caller lends a live context, registry, and NUL-terminated name.
/// `previous` is -1 or the previous matching row for this name.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_signature_row_next(
    ctx: *mut JavaContext,
    registry: *const TypeRegistry,
    qualified: *const c_char,
    previous: c_int,
) -> c_int {
    // SAFETY: All slots and strings are borrowed from the live registry,
    // context, or caller. The native index owns the chain traversal.
    unsafe {
        let view = cbm_java_file_function_index(ctx, registry);
        if !(*view.names).is_null() && *view.name_count == view.count {
            return cbm_java_indexed_signature_row(ctx, qualified, previous);
        }

        let first = previous + 1;
        if first >= view.count {
            return -1;
        }
        let qualified = CStr::from_ptr(qualified);
        for row in first..view.count {
            let name = view.name(row as usize);
            if !name.is_null() && CStr::from_ptr(name) == qualified {
                cbm_java_count_signature_scan(row - first + 1);
                return row;
            }
        }
        cbm_java_count_signature_scan(view.count - first);
        -1
    }
}

/// # Safety
///
/// C lends the file result, source tree, initialized context and registry,
/// and scratch arena for this call. The raw slots belong to those objects.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_run_single_file(
    ctx: *mut JavaContext,
    view: &FileView,
    root: &RawNode,
) {
    // SAFETY: Every import index is in range. All strings, context slots,
    // and tree nodes stay live until the native caller destroys scratch.
    unsafe {
        cbm_java_stdlib_register(view.registry, view.arena);
        java_lsp_init(
            ctx,
            view.arena,
            view.source,
            view.source_len,
            view.registry,
            null(),
            view.module,
            view.out.cast(),
        );
        let walk = cbm_java_walk_view(ctx);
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
            cbm_java_walk_file(ctx, &walk, root);
        }
    }
}
