//! Resolve Rust files as a batch and copy their result rows into the caller's arena.

use std::ffi::{c_char, c_int, c_void};

use crate::ffi_output;
use crate::native_parser::RawTree;
use crate::native_resolved_calls::Calls;
use crate::native_type_registry::Arena;
use crate::php_run::{cbm_arena_destroy, cbm_arena_init};

type Name = *const c_char;

#[repr(C)]
struct BatchFile {
    source: Name,
    length: c_int,
    module: Name,
    tree: *mut RawTree,
    definitions: *mut c_void,
    definition_count: c_int,
    import_names: *const Name,
    import_paths: *const Name,
    import_count: c_int,
}

unsafe extern "C" {
    fn cbm_run_rust_lsp_cross(
        arena: *mut Arena,
        source: Name,
        length: c_int,
        module: Name,
        definitions: *mut c_void,
        definition_count: c_int,
        import_names: *const Name,
        import_paths: *const Name,
        import_count: c_int,
        tree: *mut RawTree,
        out: &mut Calls,
    );
}

/// # Safety
/// C owns the output and scratch arenas and both file_count-element arrays.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_batch(
    arena: *mut Arena,
    scratch: *mut Arena,
    files: *const BatchFile,
    file_count: c_int,
    output: *mut Calls,
) {
    if files.is_null() || file_count <= 0 || output.is_null() {
        return;
    }
    // SAFETY: Each file lends its live strings, definitions and optional cached tree.
    unsafe {
        for index in 0..file_count as usize {
            let file = &*files.add(index);
            let out = output.add(index);
            ffi_output::write(out, Calls::EMPTY);
            if file.source.is_null() || file.length <= 0 {
                continue;
            }
            cbm_arena_init(scratch);
            let mut calls = Calls::EMPTY;
            ffi_output::written(&calls, 1);
            cbm_run_rust_lsp_cross(
                scratch,
                file.source,
                file.length,
                file.module,
                file.definitions,
                file.definition_count,
                file.import_names,
                file.import_paths,
                file.import_count,
                file.tree,
                &mut calls,
            );
            ffi_output::write(out, calls.copy_to(arena));
            cbm_arena_destroy(scratch);
        }
    }
}
