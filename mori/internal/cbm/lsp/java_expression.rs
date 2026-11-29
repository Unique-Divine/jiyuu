//! Dispatch Java expression types while the native context owns evaluation depth.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_slice, cbm_type_unknown,
};
use crate::java_type_node::{JavaContext, cbm_java_type_node_text};
use crate::native_tree::{BorrowedNode, RawNode};

// Keep these values aligned with JavaExpressionAction in java_lsp.c.
#[repr(i32)]
pub(crate) enum Action {
    Evaluate,
    ParseType,
    Identifier,
    Field,
    Method,
    New,
    Cast,
    Ternary,
    Binary,
    Unary,
    Subscript,
}

unsafe extern "C" {
    pub(crate) fn cbm_java_eval_expression_action(
        ctx: *mut JavaContext,
        node: &RawNode,
        action: c_int,
    ) -> Type;
}

fn literal_suffix(ctx: *mut JavaContext, node: BorrowedNode<'_>) -> Option<u8> {
    // SAFETY: The native caller owns the context, tree, and arena for the call.
    unsafe {
        let text = cbm_java_type_node_text(ctx, node.as_raw());
        if text.is_null() {
            return None;
        }
        CStr::from_ptr(text).to_bytes().last().copied()
    }
}

/// # Safety
///
/// C lends the context, arena, and a non-null node belonging to its tree.
/// Non-null class name pointers are arena C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_eval_expression(
    ctx: *mut JavaContext,
    arena: *mut c_void,
    node: &RawNode,
    class_qn: *const c_char,
    super_qn: *const c_char,
) -> Type {
    // SAFETY: The C entry point checks the node and depth. All child nodes
    // borrow the same live tree and the native constructors copy their names.
    unsafe {
        let node = BorrowedNode::from_root(node);
        let run = |node: BorrowedNode<'_>, action: Action| {
            cbm_java_eval_expression_action(ctx, node.as_raw(), action as c_int)
        };
        let evaluate = |child: Option<BorrowedNode<'_>>| {
            child.map_or_else(
                || cbm_type_unknown(),
                |child| run(child, Action::Evaluate),
            )
        };
        match node.kind().to_bytes() {
            b"parenthesized_expression" => {
                evaluate(node.named_children().next())
            }
            b"decimal_integer_literal"
            | b"hex_integer_literal"
            | b"binary_integer_literal"
            | b"octal_integer_literal" => {
                let name = match literal_suffix(ctx, node) {
                    Some(b'l' | b'L') => c"long",
                    _ => c"int",
                };
                cbm_type_builtin(arena, name.as_ptr())
            }
            b"decimal_floating_point_literal"
            | b"hex_floating_point_literal" => {
                let name = match literal_suffix(ctx, node) {
                    Some(b'f' | b'F') => c"float",
                    _ => c"double",
                };
                cbm_type_builtin(arena, name.as_ptr())
            }
            b"true" | b"false" | b"instanceof_expression" => {
                cbm_type_builtin(arena, c"boolean".as_ptr())
            }
            b"character_literal" => cbm_type_builtin(arena, c"char".as_ptr()),
            b"string_literal" | b"string_fragment" => {
                cbm_type_named(arena, c"java.lang.String".as_ptr())
            }
            b"this" if !class_qn.is_null() => cbm_type_named(arena, class_qn),
            b"super" => {
                let name = if super_qn.is_null() {
                    c"java.lang.Object".as_ptr()
                } else {
                    super_qn
                };
                cbm_type_named(arena, name)
            }
            b"identifier" => run(node, Action::Identifier),
            b"class_literal" => {
                cbm_type_named(arena, c"java.lang.Class".as_ptr())
            }
            b"field_access" => run(node, Action::Field),
            b"method_invocation" => run(node, Action::Method),
            b"object_creation_expression" => run(node, Action::New),
            b"array_creation_expression" => {
                let element = node.field(c"type").map_or_else(
                    || cbm_type_unknown(),
                    |child| run(child, Action::ParseType),
                );
                cbm_type_slice(arena, element)
            }
            b"cast_expression" => run(node, Action::Cast),
            b"ternary_expression" => run(node, Action::Ternary),
            b"binary_expression" => run(node, Action::Binary),
            b"unary_expression" | b"update_expression" => {
                run(node, Action::Unary)
            }
            b"array_access" => run(node, Action::Subscript),
            b"assignment_expression" => evaluate(node.field(c"right")),
            b"switch_expression" => {
                let first_arm = node
                    .named_children()
                    .filter(|child| child.kind() == c"switch_block")
                    .flat_map(|block| block.named_children())
                    .filter(|arm| arm.kind() == c"switch_rule")
                    .find_map(|arm| arm.named_children().last());
                evaluate(first_arm)
            }
            _ => cbm_type_unknown(),
        }
    }
}
