//! Recognize first-class PHP callables and locate their reference tokens.

use std::ffi::{c_char, c_int};
use std::slice;

use crate::native_tree::{BorrowedNode as Node, RawNode};

pub(crate) fn is_first_class_callable(call: Node<'_>) -> bool {
    let Some(arguments) = call.field(c"arguments") else {
        return false;
    };
    let mut semantic = arguments
        .named_children()
        .filter(|argument| argument.kind() != c"comment");
    semantic
        .next()
        .is_some_and(|child| child.kind() == c"variadic_placeholder")
        && semantic.next().is_none()
}

fn dynamic_expression(expr: Node<'_>, source: &[u8]) -> bool {
    let kind = expr.kind().to_bytes();
    if [
        b"subscript".as_slice(),
        b"element_access",
        b"index_expression",
        b"computed",
    ]
    .iter()
    .any(|part| kind.windows(part.len()).any(|window| window == *part))
    {
        return true;
    }
    let terminal = [c"property", c"field", c"attribute", c"name", c"method"]
        .into_iter()
        .find_map(|field| expr.field(field));
    let Some(terminal) = terminal else {
        return false;
    };
    source
        .get(expr.range().start..terminal.range().start)
        .and_then(|before| {
            before.iter().rev().find(|&&byte| {
                !matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
            })
        })
        == Some(&b'[')
}

fn has_dynamic_member(call: Node<'_>, source: &[u8]) -> bool {
    matches!(
        call.kind().to_bytes(),
        b"member_call_expression"
            | b"nullsafe_member_call_expression"
            | b"scoped_call_expression"
    ) && call.field(c"name").is_some_and(|name| {
        matches!(
            name.kind().to_bytes(),
            b"variable_name" | b"dynamic_variable_name"
        ) || dynamic_expression(name, source)
    })
}

fn reference_leaf<'tree>(
    call: Node<'tree>,
    source: &[u8],
) -> Option<Node<'tree>> {
    if has_dynamic_member(call, source) {
        return None;
    }
    let field = if call.kind() == c"function_call_expression" {
        c"function"
    } else {
        c"name"
    };
    let mut expr = call.field(field)?;
    // Follow the same terminal token policy as the usage extractor so the
    // pipeline can join both records for the same source occurrence.
    loop {
        if dynamic_expression(expr, source) {
            return None;
        }
        if let Some(terminal) =
            [c"property", c"field", c"attribute", c"method", c"name"]
                .into_iter()
                .find_map(|field| expr.field(field))
        {
            expr = terminal;
            continue;
        }
        let kind = expr.kind().to_bytes();
        if matches!(
            kind,
            b"identifier"
                | b"simple_identifier"
                | b"type_identifier"
                | b"field_identifier"
                | b"property_identifier"
                | b"name"
                | b"variable_name"
                | b"attribute"
                | b"symbol"
                | b"sym_lit"
                | b"user_symbol"
        ) {
            return Some(expr);
        }
        let terminal_is_last = [
            b"qualified".as_slice(),
            b"scoped",
            b"member",
            b"selector",
            b"navigation",
            b"field_expression",
        ]
        .iter()
        .any(|part| kind.windows(part.len()).any(|window| window == *part));
        let mut children = expr.named_children();
        expr = if terminal_is_last {
            children.last()?
        } else {
            children.next()?
        };
    }
}

/// # Safety
/// A nonempty source borrows that many readable bytes from the native file.
unsafe fn source_bytes<'a>(source: *const c_char, len: c_int) -> &'a [u8] {
    if source.is_null() || len <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(source.cast(), len as usize) }
    }
}

/// # Safety
/// A non-null node belongs to a live tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_first_class_callable(node: &RawNode) -> bool {
    !node.is_null() && is_first_class_callable(unsafe { Node::from_root(node) })
}

/// # Safety
/// The node belongs to the live tree for the borrowed source bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_call_has_dynamic_member(
    node: &RawNode,
    source: *const c_char,
    len: c_int,
) -> bool {
    !node.is_null()
        && has_dynamic_member(unsafe { Node::from_root(node) }, unsafe {
            source_bytes(source, len)
        })
}

/// # Safety
/// The node belongs to the live tree for the borrowed source bytes. The output
/// points to writable space for one node, which still borrows that tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_callable_reference_leaf(
    node: &RawNode,
    source: *const c_char,
    len: c_int,
    out: &mut RawNode,
) {
    *out = if node.is_null() {
        RawNode::NULL
    } else {
        reference_leaf(unsafe { Node::from_root(node) }, unsafe {
            source_bytes(source, len)
        })
        .map_or(RawNode::NULL, |leaf| *leaf.as_raw())
    };
}
