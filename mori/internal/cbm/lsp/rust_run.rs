//! Run the Rust resolver with either a local or a shared registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null_mut;
use std::slice;

use crate::ffi_output;
use crate::native_parser::{
    ParseOptions, RawLanguage, RawParser, RawTree, cbm_parse_source,
    ts_parser_delete, ts_parser_new, ts_parser_set_language, ts_tree_delete,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_registry_finalize};
use crate::rust_cargo::CargoManifest;
use crate::rust_cross_defs::cbm_rust_cross_populate;
use crate::rust_file_walk::cbm_rust_process_file;
use crate::rust_imports::{
    Resolved, add_pipeline_imports, cbm_rust_collect_uses, own_names,
};

type Name = *const c_char;
type Context = c_void;

#[repr(C)]
struct Run {
    arena: *mut Arena,
    context: *mut Context,
    source: Name,
    length: c_int,
    module: Name,
    manifest: *const CargoManifest,
    resolved: *mut c_void,
    synthetic: *mut c_void,
}

#[repr(C)]
struct LocalRun {
    run: Run,
    registry: *mut TypeRegistry,
    extraction: *mut c_void,
    import_count: c_int,
}

#[repr(C)]
struct CrossRun {
    run: Run,
    registry: *const TypeRegistry,
    scratch: *mut TypeRegistry,
    definitions: *mut c_void,
    definition_count: c_int,
    import_names: *const Name,
    import_paths: *const Name,
    import_count: c_int,
    cached_tree: *mut RawTree,
}

#[repr(C)]
struct Import {
    name: Name,
    path: Name,
}

#[repr(C)]
struct Parsed {
    parser: *mut RawParser,
    tree: *mut RawTree,
    root: RawNode,
}

unsafe extern "C" {
    fn rust_lsp_init(
        ctx: *mut Context,
        arena: *mut Arena,
        source: Name,
        length: c_int,
        registry: *const TypeRegistry,
        module: Name,
        output: *mut c_void,
    );
    fn cbm_rust_run_wiring(
        ctx: *mut Context,
        manifest: *const CargoManifest,
        synthetic: *mut c_void,
    );
    fn cbm_rust_build_local_registry(
        arena: *mut Arena,
        registry: *mut TypeRegistry,
        result: *mut c_void,
        module: Name,
        root: RawNode,
        source: Name,
    );
    fn cbm_rust_run_local_import(
        extraction: *const c_void,
        index: c_int,
    ) -> Import;
    fn tree_sitter_rust() -> *const RawLanguage;
    fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
}

/// # Safety
/// A non-null name is NUL-terminated and outlives the run.
unsafe fn text<'a>(name: Name) -> Option<&'a CStr> {
    // SAFETY: The caller lends the name.
    (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) })
}

impl Parsed {
    unsafe fn open(
        source: Name,
        length: c_int,
        cached: *mut RawTree,
    ) -> Option<Self> {
        let mut parsed = Self {
            parser: null_mut(),
            tree: cached,
            root: RawNode::NULL,
        };
        // SAFETY: The source covers length bytes and the grammar is static.
        unsafe {
            if parsed.tree.is_null() {
                parsed.parser = ts_parser_new();
                if parsed.parser.is_null() {
                    return None;
                }
                ts_parser_set_language(parsed.parser, tree_sitter_rust());
                parsed.tree = cbm_parse_source(
                    parsed.parser,
                    source,
                    length as u32,
                    ParseOptions::default(),
                );
                if parsed.tree.is_null() {
                    return None;
                }
            }
            parsed.root = ts_tree_root_node(parsed.tree);
            Some(parsed)
        }
    }
}

impl Drop for Parsed {
    fn drop(&mut self) {
        // A cached tree has no parser and stays owned by its caller.
        if !self.parser.is_null() {
            // SAFETY: This parse owns both handles until the resolver is done.
            unsafe {
                if !self.tree.is_null() {
                    ts_tree_delete(self.tree);
                }
                ts_parser_delete(self.parser);
            }
        }
    }
}

impl Run {
    /// # Safety
    /// The raw source, tree, storage, arena and registry belong to this run.
    unsafe fn start(
        &self,
        registry: *const TypeRegistry,
        root: &RawNode,
        module: Name,
    ) {
        // SAFETY: The native context is initialized in caller-owned storage.
        unsafe {
            rust_lsp_init(
                self.context,
                self.arena,
                self.source,
                self.length,
                registry,
                module,
                self.resolved,
            );
            cbm_rust_run_wiring(self.context, self.manifest, self.synthetic);
            cbm_rust_collect_uses(
                self.context,
                self.arena.cast(),
                self.source.cast(),
                self.length,
                root,
            );
        }
    }
}

/// # Safety
/// The caller lends initialized inputs and writable local context and registry storage.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_local(run: &LocalRun, root: &RawNode) {
    // SAFETY: All local rows, buffers, and the parsed source live through this walk.
    unsafe {
        let module = if run.run.module.is_null() {
            ffi_output::c_str(c"rust")
        } else {
            run.run.module
        };
        cbm_rust_build_local_registry(
            run.run.arena,
            run.registry,
            run.extraction,
            module,
            *root,
            run.run.source,
        );
        cbm_registry_finalize(run.registry);
        run.run.start(run.registry, root, module);
        add_pipeline_imports(
            run.run.context,
            (0..run.import_count).filter_map(|index| {
                let import = cbm_rust_run_local_import(run.extraction, index);
                text(import.name).zip(text(import.path))
            }),
            None,
        );
        cbm_rust_process_file(run.run.context, root);
    }
}

/// # Safety
/// The caller lends source, imports, registry data, and writable output buffers.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_cross(run: &CrossRun) {
    if run.run.source.is_null()
        || run.run.length <= 0
        || run.run.resolved.is_null()
        || (run.registry.is_null() && run.scratch.is_null())
    {
        return;
    }
    // SAFETY: A parsed tree lends its root until this run's parse handle drops.
    unsafe {
        let Some(parsed) =
            Parsed::open(run.run.source, run.run.length, run.cached_tree)
        else {
            return;
        };
        ffi_output::written(&parsed, 1);
        let registry = if run.scratch.is_null() {
            run.registry
        } else {
            cbm_rust_cross_populate(
                run.scratch,
                run.run.arena,
                run.definitions.cast(),
                run.definition_count,
                run.run.module,
            );
            run.scratch
        };
        run.run.start(registry, &parsed.root, run.run.module);
        let source = slice::from_raw_parts(
            run.run.source.cast::<u8>(),
            run.run.length as usize,
        );
        let own_names = own_names(BorrowedNode::from_root(&parsed.root), source);
        add_pipeline_imports(
            run.run.context,
            (0..run.import_count.max(0) as usize).filter_map(|index| {
                // A row without a name may come without a list of paths.
                let name = text(*run.import_names.add(index))?;
                Some((name, text(*run.import_paths.add(index))?))
            }),
            Some(Resolved {
                registry,
                own_names,
            }),
        );
        cbm_rust_process_file(run.run.context, &parsed.root);
    }
}
