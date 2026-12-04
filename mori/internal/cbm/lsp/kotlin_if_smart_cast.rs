//! Resolve Kotlin `if` bodies and bind their smart casts.

use std::ffi::{CStr, c_char, c_void};

use crate::go_eval::native::Type;
use crate::kotlin_assignments::cbm_kotlin_invalidate_branch_aliases;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_parse_type_node,
    cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_kotlin_visit_block_statements(
        ctx: *mut KotlinContext,
        block: &RawNode,
    );
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// # Safety
/// The caller lends a live context, arena, scope, and condition node from its tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_apply_if_smart_cast(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut c_void,
    condition: &RawNode,
    then_branch: bool,
) {
    if condition.is_null() || !then_branch {
        return;
    }
    // SAFETY: The non-null node comes from the caller's live tree.
    let condition = unsafe { BorrowedNode::from_root(condition) };
    match condition.kind().to_bytes() {
        b"is_expression" => {}
        b"check_expression" => {
            // SAFETY: The context owns the source and the extracted C string.
            let text =
                unsafe { cbm_kotlin_type_node_text(ctx, condition.as_raw()) };
            if text.is_null() {
                return;
            }
            let text = unsafe { CStr::from_ptr(text) }.to_bytes();
            // Preserve the source-text check used to distinguish type tests from membership.
            if !text.windows(4).any(|bytes| bytes == b" is ")
                && !text.windows(3).any(|bytes| bytes == b"!is")
            {
                return;
            }
        }
        _ => return,
    }
    let Some(left) = condition.indexed_children().find(|child| child.is_named())
    else {
        return;
    };
    let Some(right) =
        condition.indexed_children().rfind(|child| child.is_named())
    else {
        return;
    };
    if !matches!(left.kind().to_bytes(), b"identifier" | b"simple_identifier") {
        return;
    }
    // SAFETY: Both nodes are from the context's tree. The bound type and name
    // are arena-owned and live with the scope.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, left.as_raw());
        if name.is_null() {
            return;
        }
        let ty = cbm_kotlin_parse_type_node(ctx, arena, right.as_raw());
        if !cbm_type_is_unknown(ty) {
            cbm_scope_bind(scope, cbm_arena_strdup(arena, name), ty);
        }
    }
}

/// # Safety
/// The caller lends a live context and arena, its writable current-scope
/// slot, and a non-null `if` node from the same tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_if_expression(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    node: &RawNode,
) {
    // SAFETY: The context's tree remains live throughout this call.
    let expression = unsafe { BorrowedNode::from_root(node) };
    let condition = expression
        .field(c"condition")
        .or_else(|| {
            expression
                .children()
                .find(|child| child.kind() == c"condition")
        })
        .or_else(|| expression.named_children().next());
    let then_body = expression.field(c"then").or_else(|| {
        expression.named_children().skip(1).find(|child| {
            let kind = child.kind().to_bytes();
            matches!(kind, b"block" | b"control_structure_body")
                || kind
                    .windows(b"expression".len())
                    .any(|part| part == b"expression")
        })
    });

    // SAFETY: All callbacks borrow the live context, current scope, and tree.
    unsafe {
        if let Some(body) = then_body {
            *scope = cbm_scope_push(arena, *scope);
            if let Some(condition) = condition {
                cbm_kotlin_apply_if_smart_cast(
                    ctx,
                    arena,
                    *scope,
                    condition.as_raw(),
                    true,
                );
            }
            if matches!(
                body.kind().to_bytes(),
                b"block" | b"control_structure_body"
            ) {
                cbm_kotlin_visit_block_statements(ctx, body.as_raw());
            } else {
                cbm_kotlin_resolve_call_child(ctx, body.as_raw());
                cbm_kotlin_eval_expression_type(ctx, body.as_raw());
            }
            *scope = cbm_scope_pop(*scope);
        }
        if let Some(condition) = condition {
            cbm_kotlin_resolve_call_child(ctx, condition.as_raw());
        }
        cbm_kotlin_invalidate_branch_aliases(ctx, *scope, node);
    }
}
