use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, c_string_bytes};
use crate::native_tree::{BorrowedNode as Node, RawNode};

fn require_path(text: &[u8]) -> Option<&[u8]> {
    let text = c_string_bytes(text);
    let require = b"require";
    let start = text
        .windows(require.len())
        .position(|part| part == require)?;
    let suffix = &text[start..];

    // The fallback tries a double quote first, even if a single quote comes earlier.
    let open = suffix
        .iter()
        .position(|&byte| byte == b'(')
        .or_else(|| suffix.iter().position(|&byte| byte == b'"'))
        .or_else(|| suffix.iter().position(|&byte| byte == b'\''))?;
    let remainder = &suffix[open..];
    let quote = remainder
        .iter()
        .position(|&byte| matches!(byte, b'"' | b'\''))?;
    let delimiter = remainder[quote];
    let path = &remainder[quote + 1..];
    let end = path.iter().position(|&byte| byte == delimiter)?;
    Some(&path[..end])
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_lua_extract_imports(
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
        if let Some(path) = node.text(source).and_then(require_path) {
            // SAFETY: The synchronous sink copies the row into the live result arena.
            unsafe { Import::module(path).emit(context, emit) };
        }
    }
}
