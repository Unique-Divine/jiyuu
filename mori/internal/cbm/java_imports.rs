//! Java imports from Mori's live Tree-sitter tree.

use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, c_string_bytes};
use crate::native_tree::{BorrowedNode, RawNode};

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_java_extract_imports(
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
    for declaration in root
        .children()
        .filter(|node| node.kind() == c"import_declaration")
    {
        // Wildcards and the static keyword are separate from the path node.
        let path = declaration
            .indexed_children()
            .find(|node| {
                matches!(
                    node.kind().to_bytes(),
                    b"scoped_identifier" | b"identifier"
                )
            })
            .and_then(|node| node.text(source))
            .filter(|text| !c_string_bytes(text).is_empty());
        if let Some(path) = path {
            // SAFETY: The sink copies the borrowed row before returning.
            unsafe { Import::module(path).emit(context, emit) };
        }
    }
}
