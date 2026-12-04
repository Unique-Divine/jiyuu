//! Parse Kotlin type nodes into the resolver's arena-owned type records.

use std::ffi::{CStr, c_char};
use std::slice;

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

#[repr(C)]
pub(crate) struct KotlinContext {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    pub(crate) fn cbm_kotlin_eval_expression_type(
        ctx: *mut KotlinContext,
        node: &RawNode,
    ) -> Type;
    pub(crate) fn cbm_kotlin_type_node_text(
        ctx: *mut KotlinContext,
        node: &RawNode,
    ) -> *mut c_char;
    pub(crate) fn kotlin_resolve_class_name(
        ctx: *mut KotlinContext,
        name: *const c_char,
    ) -> *const c_char;
}

/// # Safety
///
/// The C entry point lends a live context and its arena. The non-null node
/// belongs to the tree parsed from the context's source. The returned type
/// is static or arena-owned.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_parse_type_node(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    node: &RawNode,
) -> Type {
    // SAFETY: The C entry point checks the node and keeps its tree alive.
    let mut node = unsafe { BorrowedNode::from_root(node) };
    let user_type = loop {
        let kind = node.kind().to_bytes();
        match kind {
            b"type" => {
                if let Some(child) =
                    node.indexed_children().find(|child| child.is_named())
                {
                    node = child;
                } else {
                    break false;
                }
            }
            b"nullable_type" | b"non_nullable_type" | b"parenthesized_type" => {
                let Some(child) =
                    node.indexed_children().find(|child| child.is_named())
                else {
                    return unsafe { cbm_type_unknown() };
                };
                node = child;
            }
            b"function_type" => return unsafe { cbm_type_unknown() },
            _ => break matches!(kind, b"user_type" | b"_simple_user_type"),
        }
    };

    // SAFETY: The native helper returns a fresh, writable C string in the
    // live arena. The resolver and type constructor only read its bytes.
    unsafe {
        let text = cbm_kotlin_type_node_text(ctx, node.as_raw());
        if text.is_null() {
            return cbm_type_unknown();
        }
        let len = CStr::from_ptr(text).count_bytes();
        let bytes = slice::from_raw_parts_mut(text.cast::<u8>(), len + 1);
        let end = bytes[..len].iter().position(|&b| b == b'<').unwrap_or(len);
        let start = if user_type {
            let mut written = 0;
            for i in 0..end {
                if !matches!(bytes[i], b' ' | b'\t' | b'\n') {
                    bytes[written] = bytes[i];
                    written += 1;
                }
            }
            if written == 0 {
                return cbm_type_unknown();
            }
            bytes[written] = 0;
            0
        } else {
            let mut end = end;
            while end > 0 && bytes[end - 1] == b'?' {
                end -= 1;
            }
            bytes[end] = 0;
            bytes[..end]
                .iter()
                .position(|&b| !matches!(b, b' ' | b'\t'))
                .unwrap_or(end)
        };
        let name = text.add(start);
        let resolved = kotlin_resolve_class_name(ctx, name);
        cbm_type_named(
            arena.cast(),
            if resolved.is_null() { name } else { resolved },
        )
    }
}
