//! Kotlin imports from Mori's live Tree-sitter tree.

use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, generic_path};
use crate::native_tree::{BorrowedNode, RawNode};

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_extract_imports(
    root: RawNode,
    source: *const c_char,
    source_len: usize,
    context: *mut c_void,
    emit: Emit,
) {
    if root.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The source and root borrow the caller's live file and tree.
    let source =
        unsafe { std::slice::from_raw_parts(source.cast(), source_len) };
    let root = unsafe { BorrowedNode::from_root(&root) };
    let header = |node| {
        if let Some(path) = generic_path(node, source) {
            // SAFETY: The sink copies the borrowed row before returning.
            unsafe { Import::module(path).emit(context, emit) };
        }
    };
    for node in root.children() {
        match node.kind().to_bytes() {
            b"import_header" => header(node),
            b"import_list" => {
                for child in node
                    .indexed_children()
                    .filter(|child| child.kind() == c"import_header")
                {
                    header(child);
                }
            }
            _ => {}
        }
    }
}
