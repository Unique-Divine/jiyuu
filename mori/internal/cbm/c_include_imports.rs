use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, strip_quotes};
use crate::native_tree::{BorrowedNode as Node, RawNode};

const NEST_LIMIT: usize = 64;

fn include_path<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    let path = node.field(c"path").or_else(|| {
        node.indexed_children().find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"string_literal" | b"system_lib_string"
            )
        })
    })?;
    let path = strip_quotes(path.text(source)?);
    let path = match path {
        [b'<', inner @ .., b'>'] => inner,
        _ => path,
    };
    (!path.is_empty()).then_some(path)
}

fn collect_includes(
    parent: Node<'_>,
    source: &[u8],
    depth: usize,
    emit: &mut impl FnMut(Import<'_>),
) {
    for node in parent.children() {
        match node.kind().to_bytes() {
            b"preproc_include" | b"preproc_import" => {
                if let Some(path) = include_path(node, source) {
                    emit(Import::module(path));
                }
            }
            b"preproc_if"
            | b"preproc_ifdef"
            | b"preproc_else"
            | b"preproc_elif"
            | b"preproc_elifdef"
            | b"linkage_specification"
            | b"declaration_list"
                if depth < NEST_LIMIT =>
            {
                collect_includes(node, source, depth + 1, emit);
            }
            _ => {}
        }
    }
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_c_extract_include_imports(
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
    collect_includes(root, source, 0, &mut |row| {
        // SAFETY: The synchronous sink copies the row into the live result arena.
        unsafe { row.emit(context, emit) };
    });
}
