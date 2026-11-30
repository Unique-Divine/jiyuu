//! Evaluate Java expression types with the context's recursion limit.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::go_eval::native::{
    Type, TypeView, cbm_type_builtin, cbm_type_named, cbm_type_slice,
    cbm_type_unknown, view_type,
};
use crate::java_access::cbm_type_is_unknown;
use crate::java_type_node::{JavaContext, cbm_java_type_node_text};
use crate::native_tree::{BorrowedNode, RawNode};

const MAX_EVAL_DEPTH: c_int = 32;

// Keep these values aligned with JavaExpressionAction in java_lsp.c.
#[repr(i32)]
pub(crate) enum Action {
    Evaluate,
    ParseType,
    Identifier,
    Field,
    Method,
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

/// The caller keeps the context's arena live for as long as the text is used.
unsafe fn operator<'a>(
    ctx: *mut JavaContext,
    node: BorrowedNode<'a>,
) -> Option<&'a CStr> {
    let token = node.unnamed_children().next()?;
    // SAFETY: The token borrows the tree and the text is stored in the arena.
    let text = unsafe { cbm_java_type_node_text(ctx, token.as_raw()) };
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

/// # Safety
///
/// C lends a live context, its depth slot and arena, and a non-null node
/// belonging to the current tree. Non-null class names are arena strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_eval_expression_guarded(
    ctx: *mut JavaContext,
    arena: *mut c_void,
    node: &RawNode,
    class_qn: *const c_char,
    super_qn: *const c_char,
    depth: *mut c_int,
) -> Type {
    // SAFETY: The depth slot is raw because evaluating a child reenters
    // this guard through the same native context.
    unsafe {
        if *depth >= MAX_EVAL_DEPTH {
            return cbm_type_unknown();
        }
        *depth += 1;
        let result =
            cbm_java_eval_expression(ctx, arena, node, class_qn, super_qn);
        *depth -= 1;
        if result.is_null() {
            cbm_type_unknown()
        } else {
            result
        }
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
    // SAFETY: The entry point checks the node and depth. All child nodes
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
        let parse_type = |child: Option<BorrowedNode<'_>>| {
            child.map_or_else(
                || cbm_type_unknown(),
                |child| run(child, Action::ParseType),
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
            b"object_creation_expression" => {
                let ty = node.field(c"type").or_else(|| {
                    node.named_children().find(|child| {
                        matches!(
                            child.kind().to_bytes(),
                            b"type_identifier"
                                | b"scoped_type_identifier"
                                | b"generic_type"
                        )
                    })
                });
                parse_type(ty)
            }
            b"array_creation_expression" => {
                let element = parse_type(node.field(c"type"));
                cbm_type_slice(arena, element)
            }
            b"cast_expression" => parse_type(node.field(c"type")),
            b"ternary_expression" => {
                let consequence = evaluate(node.field(c"consequence"));
                if cbm_type_is_unknown(consequence) {
                    evaluate(node.field(c"alternative"))
                } else {
                    consequence
                }
            }
            b"binary_expression" => {
                let op =
                    operator(ctx, node).map_or(b"".as_slice(), CStr::to_bytes);
                if matches!(
                    op,
                    b"==" | b"!=" | b"<" | b">" | b"<=" | b">=" | b"&&" | b"||"
                ) {
                    return cbm_type_builtin(arena, c"boolean".as_ptr());
                }
                let left = node.field(c"left");
                if op == b"+" {
                    let lhs = evaluate(left);
                    let rhs = evaluate(node.field(c"right"));
                    if matches!(view_type(lhs), TypeView::Named(name) if name == c"java.lang.String")
                        || matches!(view_type(rhs), TypeView::Named(name) if name == c"java.lang.String")
                    {
                        return cbm_type_named(
                            arena,
                            c"java.lang.String".as_ptr(),
                        );
                    }
                }
                evaluate(left)
            }
            b"unary_expression" | b"update_expression" => {
                if operator(ctx, node) == Some(c"!") {
                    return cbm_type_builtin(arena, c"boolean".as_ptr());
                }
                evaluate(
                    node.field(c"operand")
                        .or_else(|| node.named_children().next()),
                )
            }
            b"array_access" => match view_type(evaluate(node.field(c"array"))) {
                TypeView::Slice(element) => element,
                _ => cbm_type_unknown(),
            },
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
