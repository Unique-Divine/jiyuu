use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, c_string_bytes, strip_quotes};
use crate::native_tree::{BorrowedNode as Node, RawNode};

fn require_path<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    let method = node
        .field(c"method")
        .or_else(|| node.indexed_children().next())?;
    if !matches!(
        c_string_bytes(method.text(source)?),
        b"require" | b"require_relative"
    ) {
        return None;
    }

    let args = node
        .field(c"arguments")
        .or_else(|| node.indexed_children().nth(1))?;
    let arg = args
        .indexed_children()
        .find(|child| {
            matches!(child.kind().to_bytes(), b"string" | b"string_literal")
        })
        .unwrap_or(args);
    let path = strip_quotes(arg.text(source)?);
    (!path.is_empty()).then_some(path)
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ruby_extract_imports(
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
    let root = unsafe { Node::from_root(&root) };
    for node in root.children() {
        if matches!(node.kind().to_bytes(), b"call" | b"command_call")
            && let Some(path) = require_path(node, source)
        {
            // SAFETY: The synchronous sink copies the row into the live result arena.
            unsafe { Import::module(path).emit(context, emit) };
        }
    }
}
