//! Resolve Kotlin `if` bodies and bind their smart casts.

use std::ffi::c_void;

use crate::kotlin_assignments::cbm_kotlin_invalidate_branch_aliases;
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_eval_expression_type};
use crate::kotlin_type_tests::{TypeTests, condition};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_kotlin_visit_block_statements(
        ctx: *mut KotlinContext,
        block: &RawNode,
    );
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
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
    if condition.is_null() {
        return;
    }
    // SAFETY: The non-null node comes from the caller's live tree.
    unsafe {
        let tests = TypeTests { ctx, arena };
        let condition = BorrowedNode::from_root(condition);
        tests.bind(scope, &tests.facts(condition, then_branch));
    }
}

/// Visit each branch of an `if` in a scope with its casts.
///
/// # Safety
/// The caller lends a live context and arena, its writable current-scope
/// slot, and an `if` from the same tree.
pub(crate) unsafe fn in_branches<'tree>(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    expression: BorrowedNode<'tree>,
    mut visit: impl FnMut(BorrowedNode<'tree>),
) {
    for (branch, then_branch) in
        [(c"consequence", true), (c"alternative", false)]
    {
        let Some(body) = expression.field(branch) else {
            continue;
        };
        // SAFETY: The caller lends the context, the scope slot and the tree.
        unsafe {
            *scope = cbm_scope_push(arena, *scope);
            if let Some(condition) = condition(expression) {
                cbm_kotlin_apply_if_smart_cast(
                    ctx,
                    arena,
                    *scope,
                    condition.as_raw(),
                    then_branch,
                );
            }
            visit(body);
            *scope = cbm_scope_pop(*scope);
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

    // SAFETY: All callbacks borrow the live context, current scope, and tree.
    unsafe {
        in_branches(ctx, arena, scope, expression, |body| {
            if matches!(
                body.kind().to_bytes(),
                b"block" | b"control_structure_body"
            ) {
                cbm_kotlin_visit_block_statements(ctx, body.as_raw());
            } else {
                cbm_kotlin_resolve_call_child(ctx, body.as_raw());
                cbm_kotlin_eval_expression_type(ctx, body.as_raw());
            }
        });
        if let Some(condition) = condition(expression) {
            cbm_kotlin_resolve_call_child(ctx, condition.as_raw());
        }
        cbm_kotlin_invalidate_branch_aliases(ctx, *scope, node);
        TypeTests { ctx, arena }.end_casts(*scope, expression);
    }
}
