//! C# imports from Mori's live Tree-sitter tree.

use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, c_string_bytes, generic_path};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strndup};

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

/// Add a directive as `CBMDefinition.usings` holds it.
fn push_using(
    out: &mut Vec<u8>,
    node: BorrowedNode<'_>,
    source: &[u8],
    in_namespace: bool,
) {
    let (mut alias, mut target) = (None, None);
    for child in node.children() {
        match child.kind().to_bytes() {
            // It imports members, not the types of a namespace.
            b"static" => return,
            b"=" => alias = target.take(),
            _ if child.is_named() && child.kind() != c"comment" => {
                target = child.text(source);
            }
            _ => {}
        }
    }
    let Some(target) =
        target.filter(|text| !text.contains(&b'|') && !text.contains(&b'='))
    else {
        return;
    };
    if !out.is_empty() {
        out.push(b'|');
    }
    if in_namespace {
        out.push(b'+');
    }
    if let Some(alias) = alias {
        out.extend_from_slice(alias);
        out.push(b'=');
    }
    out.extend_from_slice(target);
}

/// The `using` lines that a type sees, or null when there are none. The caller
/// lends the live tree, its source and the arena that owns the result.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_csharp_type_usings(
    arena: *mut Arena,
    node: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the tree and its source for this call.
    let (source, node) = unsafe {
        (
            std::slice::from_raw_parts(source.cast::<u8>(), source_len),
            BorrowedNode::from_root(&node),
        )
    };
    let mut out = Vec::new();
    let mut scope = node.parent();
    while let Some(current) = scope {
        scope = current.parent();
        let mut in_namespace = scope.is_some();
        for child in current.children() {
            match child.kind().to_bytes() {
                b"using_directive" => {
                    push_using(&mut out, child, source, in_namespace);
                }
                // The lines after `namespace K;` are inside it.
                b"file_scoped_namespace_declaration" => in_namespace = true,
                // The directives come first.
                kind if kind.ends_with(b"_declaration") => break,
                _ => {}
            }
        }
    }
    if out.is_empty() {
        return std::ptr::null();
    }
    // SAFETY: The arena copies the text.
    unsafe { cbm_arena_strndup(arena, out.as_ptr().cast(), out.len()) }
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
