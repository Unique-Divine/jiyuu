//! Extract relation names from Jinja expressions in SQL models.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::native_parser::{
    RawLanguage, RawTree, ts_parser_delete, ts_parser_new,
    ts_parser_parse_string, ts_parser_set_language, ts_tree_delete,
};
use crate::native_tree::{BorrowedNode, RawNode, TreeCursor};

unsafe extern "C" {
    fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
}

fn model_name(path: &[u8]) -> Option<&[u8]> {
    let base = path.rsplit(|byte| matches!(byte, b'/' | b'\\')).next()?;
    let stem = base
        .iter()
        .rposition(|&byte| byte == b'.')
        .map_or(base, |dot| &base[..dot]);
    (!stem.is_empty()).then_some(stem)
}

fn c_text<'source>(
    node: BorrowedNode<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    node.text(source)?.split(|&byte| byte == 0).next()
}

fn unquote(text: &[u8]) -> &[u8] {
    match text {
        [quote @ (b'"' | b'\''), inner @ .., end] if quote == end => inner,
        _ => text,
    }
}

/// Walk the subtree in pre-order without recursion on nested Jinja input.
fn preorder(root: BorrowedNode<'_>, mut visit: impl FnMut(RawNode)) {
    // SAFETY: The root borrow keeps its tree live through cursor drop.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    loop {
        visit(cursor.node());
        if cursor.first_child() {
            continue;
        }
        while !cursor.next_sibling() {
            if !cursor.parent() {
                return;
            }
        }
    }
}

fn last_literal(node: BorrowedNode<'_>) -> Option<std::ops::Range<usize>> {
    let mut last = None;
    preorder(node, |raw| {
        // SAFETY: The cursor yields a node from the live Jinja tree.
        let child = unsafe { BorrowedNode::from_root(&raw) };
        if child.kind() == c"lit_string" {
            last = Some(child.range());
        }
    });
    last
}

type StoreRelation = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    usize,
    *const u8,
    usize,
    u32,
    u32,
);

/// # Safety
/// The caller lends initialized source bytes, a C path, and a static Jinja
/// grammar. The sink must copy any bytes it keeps before returning.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_dbt(
    source: *const u8,
    source_len: u32,
    path: *const c_char,
    grammar: *const RawLanguage,
    context: *mut c_void,
    store_relation: StoreRelation,
) {
    // SAFETY: C supplies the initialized SQL source and NUL-terminated path.
    let bytes =
        unsafe { std::slice::from_raw_parts(source, source_len as usize) };
    if !bytes.windows(2).any(|pair| pair == b"{{") {
        return;
    }
    let Some(model) = model_name(unsafe { CStr::from_ptr(path) }.to_bytes())
    else {
        return;
    };
    // SAFETY: This parser and tree are local to this call. The C SQL parser
    // stays owned by the primary extraction pass.
    let tree = unsafe {
        let parser = ts_parser_new();
        if parser.is_null() {
            return;
        }
        let tree = if ts_parser_set_language(parser, grammar) {
            ts_parser_parse_string(
                parser,
                ptr::null(),
                source.cast(),
                source_len,
            )
        } else {
            ptr::null_mut()
        };
        ts_parser_delete(parser);
        tree
    };
    if tree.is_null() {
        return;
    }

    // SAFETY: The tree remains live throughout both nested cursor walks.
    let raw = unsafe { ts_tree_root_node(tree) };
    let root = unsafe { BorrowedNode::from_root(&raw) };
    preorder(root, |raw| {
        let node = unsafe { BorrowedNode::from_root(&raw) };
        if node.kind() != c"fn_call" {
            return;
        }
        let function = node.field(c"fn_name").or_else(|| {
            node.indexed_children()
                .find(|child| child.kind() == c"identifier")
        });
        if !matches!(
            function.and_then(|name| c_text(name, bytes)),
            Some(b"ref" | b"source")
        ) {
            return;
        }
        if let Some(range) = last_literal(node)
            && let Some(text) = bytes.get(range.clone())
            && let Some(text) = text.split(|&byte| byte == 0).next()
            && !unquote(text).is_empty()
        {
            let name = unquote(text);
            // SAFETY: Both spans are borrowed from the caller, and the sink
            // copies them before it returns.
            unsafe {
                store_relation(
                    context,
                    model.as_ptr(),
                    model.len(),
                    name.as_ptr(),
                    name.len(),
                    range.start as u32,
                    range.end as u32,
                );
            }
        }
    });
    // SAFETY: Both cursor walks have finished and the tree is uniquely owned.
    unsafe { ts_tree_delete(tree) };
}
