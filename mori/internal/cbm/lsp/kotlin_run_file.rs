//! Run the Kotlin resolver against the original or repaired source tree.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::kotlin_builtins::cbm_kotlin_inject_builtins;
use crate::kotlin_source_repair::cbm_kotlin_repair_source;
use crate::native_parser::{
    RawLanguage, RawTree, ts_parser_delete, ts_parser_new,
    ts_parser_parse_string, ts_parser_set_language, ts_tree_delete,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, cbm_arena_strndup};

unsafe extern "C" {
    pub(crate) fn tree_sitter_kotlin() -> *const RawLanguage;
    pub(crate) fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
    fn cbm_kotlin_log_repair(
        source_len: c_int,
        patched: *const c_char,
        patched_len: c_int,
    );
    fn cbm_kotlin_log_reparse(step: *const c_char, address: *const c_void);
    fn cbm_kotlin_resolve_local_file(
        arena: *mut Arena,
        result: *mut c_void,
        source: *const c_char,
        source_len: c_int,
        module: *const c_char,
        project: *const c_char,
        root: &RawNode,
    );
}

/// # Safety
///
/// The caller lends a live result and arena, a non-null node from the source
/// tree, and NUL-terminated source and module strings. A null module denotes
/// the empty string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_run_file(
    arena: *mut Arena,
    result: *mut c_void,
    source: *const c_char,
    source_len: c_int,
    module: *const c_char,
    debug: bool,
    root: &RawNode,
) {
    // SAFETY: Both source buffers and syntax trees remain live during resolution.
    unsafe {
        let mut patched_len = 0;
        let patched = cbm_kotlin_repair_source(
            arena,
            source,
            source_len,
            &mut patched_len,
        );
        if debug {
            cbm_kotlin_log_repair(source_len, patched, patched_len);
        }
        let mut tree = ptr::null_mut();
        if !patched.is_null() {
            let parser = ts_parser_new();
            if !parser.is_null() {
                let language = tree_sitter_kotlin();
                if debug {
                    cbm_kotlin_log_reparse(
                        c"tree_sitter_kotlin lang".as_ptr(),
                        language.cast(),
                    );
                }
                ts_parser_set_language(parser, language);
                tree = ts_parser_parse_string(
                    parser,
                    ptr::null(),
                    patched,
                    patched_len as u32,
                );
                ts_parser_delete(parser);
                if debug {
                    cbm_kotlin_log_reparse(
                        c"re-parse result tree".as_ptr(),
                        tree.cast(),
                    );
                }
            }
        }
        let (use_root, use_source, use_len) = if tree.is_null() {
            (*root, source, source_len)
        } else {
            (ts_tree_root_node(tree), patched.cast_const(), patched_len)
        };

        let module = if module.is_null() {
            c"".as_ptr()
        } else {
            module
        };
        let project = project_prefix(arena, module);
        cbm_kotlin_resolve_local_file(
            arena, result, use_source, use_len, module, project, &use_root,
        );
        cbm_kotlin_inject_builtins(result, arena.cast());
        if !tree.is_null() {
            ts_tree_delete(tree);
        }
    }
}

/// # Safety
/// The arena is live and the module is a non-null C string.
pub(crate) unsafe fn project_prefix(
    arena: *mut Arena,
    module: *const c_char,
) -> *const c_char {
    // SAFETY: The caller supplies the live string and arena above.
    unsafe {
        match CStr::from_ptr(module)
            .to_bytes()
            .iter()
            .position(|&byte| byte == b'.')
        {
            Some(end) => {
                let prefix = cbm_arena_strndup(arena, module, end);
                if prefix.is_null() {
                    c"".as_ptr()
                } else {
                    prefix
                }
            }
            None => module,
        }
    }
}
