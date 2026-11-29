//! Drive the native cross-file resolver for each file in a batch.

use std::ffi::{c_char, c_int, c_void};

use crate::native_type_registry::Arena;

type Names = *const *const c_char;

#[repr(C)]
struct BatchFile {
    source: *const c_char,
    source_len: c_int,
    module: *const c_char,
    js: bool,
    jsx: bool,
    dts: bool,
    tree: *mut c_void,
    defs: *mut c_void,
    def_count: c_int,
    import_names: Names,
    import_qns: Names,
    import_count: c_int,
}

#[repr(C)]
struct ResolvedCalls {
    items: *mut c_void,
    count: c_int,
    capacity: c_int,
}

unsafe extern "C" {
    fn cbm_run_ts_lsp_cross(
        arena: *mut Arena,
        source: *const c_char,
        source_len: c_int,
        module: *const c_char,
        js: bool,
        jsx: bool,
        dts: bool,
        defs: *mut c_void,
        def_count: c_int,
        import_names: Names,
        import_qns: Names,
        import_count: c_int,
        tree: *mut c_void,
        out: *mut ResolvedCalls,
    );
}

/// The caller lends both arrays of `count` rows and the arena, sources,
/// definition lists, and any cached trees for the duration of the batch.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_batch_cross(
    arena: *mut Arena,
    files: *const BatchFile,
    count: c_int,
    out: *mut ResolvedCalls,
) {
    if arena.is_null() || files.is_null() || out.is_null() {
        return;
    }
    for i in 0..count {
        // SAFETY: Each row stays live through the native call. The native
        // resolver owns any tree it parses and borrows a supplied tree.
        unsafe {
            let file = &*files.add(i as usize);
            cbm_run_ts_lsp_cross(
                arena,
                file.source,
                file.source_len,
                file.module,
                file.js,
                file.jsx,
                file.dts,
                file.defs,
                file.def_count,
                file.import_names,
                file.import_qns,
                file.import_count,
                file.tree,
                out.add(i as usize),
            );
        }
    }
}
