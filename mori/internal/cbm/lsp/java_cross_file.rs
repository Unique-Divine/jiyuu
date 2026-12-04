//! Resolve Java files with either a private registry or an overlay.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::java_cross_defs::cbm_java_register_cross_defs;
use crate::java_type_node::JavaContext;
use crate::java_walk::{
    ImportKind, cbm_java_walk_file, cbm_java_walk_view, java_lsp_add_import,
    process_file_root,
};
use crate::native_calls::CallArray;
use crate::native_parser::{
    ParseOptions, RawLanguage, RawTree, cbm_parse_source, ts_parser_delete,
    ts_parser_new, ts_parser_set_language, ts_tree_delete,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_finalize_into,
};

#[repr(C)]
struct CrossFileInput {
    source: *const c_char,
    cached_tree: *mut RawTree,
    import_names: *const *const c_char,
    import_qns: *const *const c_char,
    source_len: c_int,
    import_count: c_int,
}

#[repr(C)]
struct OverlayView {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    result: *const c_void,
    scratch: *mut Arena,
    tail_arena: *mut *mut Arena,
    module: *const c_char,
    out: *mut CallArray,
    input: CrossFileInput,
    def_count: c_int,
}

#[repr(C)]
struct FallbackView {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    scratch: *mut Arena,
    defs: *const c_void,
    module: *const c_char,
    out: *mut c_void,
    input: CrossFileInput,
    def_count: c_int,
}

/// Matches the native CBMBatchJavaLSPFile row.
#[repr(C)]
struct BatchFile {
    source: *const c_char,
    source_len: c_int,
    module: *const c_char,
    cached_tree: *mut RawTree,
    defs: *mut c_void,
    def_count: c_int,
    import_names: *const *const c_char,
    import_qns: *const *const c_char,
    import_count: c_int,
}

unsafe extern "C" {
    fn java_lsp_register_file_defs(
        ctx: *mut JavaContext,
        registry: *mut TypeRegistry,
        result: *const c_void,
    );
    fn cbm_pxc_count_perfile_defs(defs: u64);
    fn tree_sitter_java() -> *const RawLanguage;
    fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
    fn cbm_arena_init(arena: *mut Arena);
    fn cbm_arena_destroy(arena: *mut Arena);
    pub(crate) fn cbm_java_stdlib_register(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
    );
    pub(crate) fn java_lsp_init(
        ctx: *mut JavaContext,
        arena: *mut Arena,
        source: *const c_char,
        source_len: c_int,
        registry: *const TypeRegistry,
        package: *const c_char,
        module: *const c_char,
        out: *mut c_void,
    );
    fn cbm_run_java_lsp_cross(
        arena: *mut Arena,
        source: *const c_char,
        source_len: c_int,
        module: *const c_char,
        defs: *mut c_void,
        def_count: c_int,
        import_names: *const *const c_char,
        import_qns: *const *const c_char,
        import_count: c_int,
        cached_tree: *mut RawTree,
        out: *mut CallArray,
    );
}

#[cfg(feature = "native-engine-test-seams")]
thread_local! {
    static CROSS_PARSE_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_java_test_cross_parse_count() -> u32 {
    CROSS_PARSE_COUNT.get()
}

/// # Safety
///
/// The source lends `len` readable bytes. The caller owns any returned tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_parse_cross_tree(
    source: *const c_char,
    len: u32,
) -> *mut RawTree {
    #[cfg(feature = "native-engine-test-seams")]
    CROSS_PARSE_COUNT.set(CROSS_PARSE_COUNT.get().wrapping_add(1));

    // SAFETY: A new parser is private to this call. The source stays live
    // for the parse, and the Java grammar lives for the process.
    unsafe {
        let parser = ts_parser_new();
        if parser.is_null() {
            return null_mut();
        }
        ts_parser_set_language(parser, tree_sitter_java());
        let tree =
            cbm_parse_source(parser, source, len, ParseOptions::default());
        ts_parser_delete(parser);
        tree
    }
}

impl CrossFileInput {
    unsafe fn apply_imports(&self, ctx: *mut JavaContext) {
        // SAFETY: Both arrays lend import_count entries when it is positive.
        unsafe {
            for i in 0..self.import_count as isize {
                let name = *self.import_names.offset(i);
                if name.is_null() {
                    continue;
                }
                let qn = *self.import_qns.offset(i);
                if !qn.is_null() {
                    java_lsp_add_import(
                        ctx,
                        name,
                        qn,
                        ImportKind::Type as c_int,
                    );
                }
            }
        }
    }

    unsafe fn resolve(&self, scratch: *mut Arena, walk: impl FnOnce(&RawNode)) {
        // SAFETY: The source and any cached tree remain live through the
        // walk. The caller transfers cleanup of the index arena.
        unsafe {
            let owns_tree = self.cached_tree.is_null();
            let tree = if owns_tree {
                cbm_java_parse_cross_tree(self.source, self.source_len as u32)
            } else {
                self.cached_tree
            };
            if !tree.is_null() {
                walk(&ts_tree_root_node(tree));
            }
            cbm_arena_destroy(scratch);
            if owns_tree && !tree.is_null() {
                ts_tree_delete(tree);
            }
        }
    }
}

/// # Safety
/// C lends the initialized context and private registry, the source, and
/// any cached tree for that source. Both import arrays contain
/// `import_count` entries when the count is positive. The call takes
/// responsibility for destroying the scratch arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_run_file_overlay(
    ctx: *mut JavaContext,
    view: &OverlayView,
) {
    // SAFETY: Registry writes target this file's overlay. The cached tree
    // and import strings stay live through the walk.
    unsafe {
        java_lsp_init(
            ctx,
            view.arena,
            view.input.source,
            view.input.source_len,
            view.registry,
            null(),
            view.module,
            view.out.cast(),
        );
        cbm_arena_init(view.scratch);
        *view.tail_arena = view.scratch;
        let walk = cbm_java_walk_view(ctx);
        java_lsp_register_file_defs(ctx, view.registry, view.result);
        cbm_pxc_count_perfile_defs(view.def_count as u64);
        cbm_registry_finalize_into(view.registry, view.scratch);

        view.input.resolve(view.scratch, |root| {
            view.input.apply_imports(ctx);
            if !root.is_null() {
                cbm_java_walk_file(ctx, &walk, root);
            }
        });
    }
}

/// # Safety
/// C lends storage for the context and scratch arena, an initialized registry
/// and the source, definitions, imports, and optional
/// cached tree for this file. The output may be null.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_run_cross_fallback(
    ctx: *mut JavaContext,
    view: &FallbackView,
) {
    // SAFETY: The registry and context are private to this call. The source
    // and borrowed rows stay live through the walk.
    unsafe {
        cbm_java_stdlib_register(view.registry, view.arena);
        cbm_java_register_cross_defs(
            view.arena,
            view.registry,
            view.defs,
            view.def_count,
        );
        // Release the lookup indexes when this file finishes.
        cbm_arena_init(view.scratch);
        cbm_registry_finalize_into(view.registry, view.scratch);
        view.input.resolve(view.scratch, |root| {
            java_lsp_init(
                ctx,
                view.arena,
                view.input.source,
                view.input.source_len,
                view.registry,
                null(),
                view.module,
                view.out,
            );
            view.input.apply_imports(ctx);
            process_file_root(ctx, root);
        });
    }
}

/// # Safety
/// When `files` is non-null and `file_count` is positive, the caller
/// supplies that many file rows and initialized output arrays. Each file
/// lends its source, definitions, imports, and optional tree as required
/// by the single-file fallback.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_batch_java_lsp_cross(
    arena: *mut Arena,
    files: *mut BatchFile,
    file_count: c_int,
    out: *mut CallArray,
) {
    if files.is_null() || file_count <= 0 {
        return;
    }

    for i in 0..file_count as usize {
        // SAFETY: Both arrays contain this index. The fallback borrows
        // the input row and appends to the matching output slot.
        unsafe {
            let file = &*files.add(i);
            cbm_run_java_lsp_cross(
                arena,
                file.source,
                file.source_len,
                file.module,
                file.defs,
                file.def_count,
                file.import_names,
                file.import_qns,
                file.import_count,
                file.cached_tree,
                out.add(i),
            );
        }
    }
}
