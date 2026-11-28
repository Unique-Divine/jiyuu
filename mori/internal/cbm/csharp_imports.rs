//! C# imports from Mori's live Tree-sitter tree.

use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, c_string_bytes, generic_path};
use crate::native_tree::{BorrowedNode, RawNode};

fn using_directive<'source>(
    node: BorrowedNode<'_>,
    source: &'source [u8],
) -> Option<Import<'source>> {
    let path = node
        .named_children()
        .filter(|child| {
            matches!(
                child.kind().to_bytes(),
                b"qualified_name"
                    | b"identifier"
                    | b"member_access_expression"
                    | b"name"
            )
        })
        .last()
        .and_then(|child| child.text(source))
        .filter(|text| !c_string_bytes(text).is_empty());
    let Some(path) = path else {
        return generic_path(node, source).map(Import::module);
    };
    let mut row = Import::module(path);
    if let Some(alias) = node.field(c"alias") {
        row.local = alias.text(source);
    }
    Some(row)
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_csharp_extract_imports(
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
    for directive in root
        .children()
        .filter(|node| node.kind() == c"using_directive")
    {
        if let Some(row) = using_directive(directive, source) {
            // SAFETY: The sink copies the borrowed row before returning.
            unsafe { row.emit(context, emit) };
        }
    }
}
