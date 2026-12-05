//! Resolve declared PHP types to the LSP's arena-owned type records.

use std::ffi::c_void;

use crate::go_eval::native::{
    Type, TypeView, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
    view_type,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::php_names::{cbm_php_is_builtin_type_name, php_resolve_class_name};
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};

fn is_concrete(ty: Type) -> bool {
    match unsafe { view_type(ty) } {
        TypeView::Unknown => false,
        TypeView::Builtin(name) => name != c"null",
        _ => true,
    }
}

struct TypeParser {
    ctx: *mut PhpContext,
    arena: *mut c_void,
}

// The parser is scoped to a single native call. Its context and arena remain
// live, and every node borrows the tree that the native caller owns.
impl TypeParser {
    fn parse(&self, node: BorrowedNode<'_>) -> Type {
        let kind = node.kind();
        match kind.to_bytes() {
            b"optional_type" => {
                if let Some(child) = node.named_children().next() {
                    return self.parse(child);
                }
            }
            b"union_type"
            | b"intersection_type"
            | b"disjunctive_normal_form_type" => {
                // The resolver uses the first concrete member, skipping null.
                for child in node.named_children() {
                    let ty = self.parse(child);
                    if is_concrete(ty) {
                        return ty;
                    }
                }
            }
            _ => {
                // SAFETY: The live context allocates the node text in its arena.
                let text = unsafe { cbm_php_node_text(self.ctx, node.as_raw()) };
                if kind == c"primitive_type" {
                    let name = if text.is_null() {
                        c"mixed".as_ptr()
                    } else {
                        text
                    };
                    return unsafe { cbm_type_builtin(self.arena, name) };
                }
                if !text.is_null() {
                    if !matches!(
                        kind.to_bytes(),
                        b"named_type" | b"qualified_name" | b"name"
                    ) && unsafe { cbm_php_is_builtin_type_name(text) }
                    {
                        return unsafe { cbm_type_builtin(self.arena, text) };
                    }
                    let name = unsafe { php_resolve_class_name(self.ctx, text) };
                    if !name.is_null() {
                        return unsafe { cbm_type_named(self.arena, name) };
                    }
                }
            }
        }
        unsafe { cbm_type_unknown() }
    }
}

/// # Safety
///
/// C supplies a live PHP context and its arena. A non-null node belongs to
/// the tree parsed from that context's source. The returned type remains
/// owned by the arena, or is the static unknown type.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_parse_type_node(
    ctx: *mut PhpContext,
    arena: *mut c_void,
    node: &RawNode,
) -> Type {
    if node.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    TypeParser { ctx, arena }.parse(unsafe { BorrowedNode::from_root(node) })
}
