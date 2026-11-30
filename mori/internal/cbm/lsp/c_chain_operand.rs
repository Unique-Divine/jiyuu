//! Pick the operand a C or C++ expression evaluates first in a chain.

use std::ffi::c_char;
use std::slice;

use crate::ffi_output::write;
use crate::native_tree::{BorrowedNode, RawNode};

/// The source covers its declared byte span and belongs to this node's tree.
unsafe fn binary_yields_bool(
    node: BorrowedNode<'_>,
    source: *const c_char,
    source_len: u32,
) -> bool {
    let Some(operator) = node.indexed_children().find(|child| !child.is_named())
    else {
        return false;
    };
    let range = operator.range();
    if range.end > source_len as usize {
        return true;
    }
    if range.is_empty() {
        return false;
    }
    // SAFETY: The range is nonempty and within the caller's live source.
    let bytes = unsafe {
        slice::from_raw_parts(source.add(range.start).cast::<u8>(), range.len())
    };
    matches!(
        bytes,
        b"==" | b"!=" | b"<" | b">" | b"<=" | b">=" | b"&&" | b"||"
    )
}

/// The source covers its declared byte span and belongs to this node's tree.
pub(super) unsafe fn operand(
    node: BorrowedNode<'_>,
    source: *const c_char,
    source_len: u32,
) -> Option<BorrowedNode<'_>> {
    match node.kind().to_bytes() {
        b"field_expression" => {
            node.field(c"field")?;
            node.field(c"argument")
        }
        b"call_expression" => {
            let callee = node.field(c"function")?;
            // Leaf callees don't continue a chain. This also skips qualified
            // std::move and std::forward, which evaluate their argument first.
            (!matches!(
                callee.kind().to_bytes(),
                b"identifier"
                    | b"qualified_identifier"
                    | b"scoped_identifier"
                    | b"template_function"
            ))
            .then_some(callee)
        }
        b"subscript_expression" => node.field(c"argument"),
        b"binary_expression" => {
            // SAFETY: The caller lends the tree's source for operator checks.
            if unsafe { binary_yields_bool(node, source, source_len) } {
                return None;
            }
            node.field(c"left")
        }
        b"conditional_expression" => node.field(c"consequence"),
        b"parenthesized_expression" => node.named_children().next(),
        b"comma_expression" => node.field(c"right"),
        _ => None,
    }
}

/// C lends a live node and source, and writable storage for the selected node.
/// The returned node, when present, borrows the same tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_chain_operand(
    node: RawNode,
    source: *const c_char,
    source_len: u32,
    out: *mut RawNode,
) {
    // SAFETY: C supplies the live tree and source, and owns the output.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let selected = operand(node, source, source_len)
            .map_or(RawNode::NULL, |node| *node.as_raw());
        write(out, selected);
    }
}
