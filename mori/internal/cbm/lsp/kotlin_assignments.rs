//! Track exact callable aliases across Kotlin assignments and branches.

use std::ffi::{c_char, c_void};
use std::ptr;

use crate::kotlin_expression_nodes::{
    cbm_kotlin_exact_callable_reference_target, cbm_scope_contains,
};
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::TypeRegistry;

unsafe extern "C" {
    fn cbm_scope_update_callable(
        scope: *mut c_void,
        name: *const c_char,
        callable: *const c_char,
    ) -> bool;
}

pub(crate) fn bare_identifier(
    mut node: BorrowedNode<'_>,
) -> Option<BorrowedNode<'_>> {
    for _ in 0..5 {
        match node.kind().to_bytes() {
            b"identifier" | b"simple_identifier" => return Some(node),
            b"directly_assignable_expression"
            | b"assignable_expression"
            | b"parenthesized_directly_assignable_expression"
            | b"expression"
            | b"primary_expression"
            | b"parenthesized_expression"
                if node.named_child_count() == 1 =>
            {
                node = node.named_children().next()?;
            }
            _ => return None,
        }
    }
    None
}

fn assignment_target(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    let left = node
        .field(c"left")
        .or_else(|| node.named_children().next())?;
    bare_identifier(left)
}

/// # Safety
/// The caller lends a node from a live tree and a writable output slot.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_bare_assignable_identifier(
    node: &RawNode,
    identifier: *mut RawNode,
) -> bool {
    if node.is_null() {
        return false;
    }
    // SAFETY: A non-null node borrows the caller's live tree.
    let Some(node) = bare_identifier(unsafe { BorrowedNode::from_root(node) })
    else {
        return false;
    };
    // SAFETY: The caller lends a writable output slot.
    unsafe { identifier.write(*node.as_raw()) };
    true
}

/// # Safety
/// The context and registry stay live, and the assignment belongs to the
/// context's source tree. The scope slot belongs to the context and can
/// change during RHS evaluation.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_bind_assignment(
    ctx: *mut KotlinContext,
    scope: *mut *mut c_void,
    registry: *const TypeRegistry,
    assignment: &RawNode,
) {
    if assignment.is_null() {
        return;
    }
    // SAFETY: The assignment borrows the context's tree.
    let assignment = unsafe { BorrowedNode::from_root(assignment) };
    let Some(left) = assignment_target(assignment) else {
        return;
    };
    let Some(right) = assignment.field(c"right").or_else(|| {
        (assignment.named_child_count() > 1)
            .then(|| assignment.named_children().last())
            .flatten()
    }) else {
        return;
    };
    // SAFETY: The scope slot, names, and nodes all borrow the caller's context.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, left.as_raw());
        if name.is_null() || !cbm_scope_contains(*scope, name) {
            return;
        }
        let callable = cbm_kotlin_exact_callable_reference_target(
            ctx,
            *scope,
            registry,
            right.as_raw(),
        );
        cbm_kotlin_eval_expression_type(ctx, right.as_raw());
        cbm_scope_update_callable(*scope, name, callable);
    }
}

/// # Safety
/// The context and scope stay live, and the node belongs to the context's
/// source tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_invalidate_branch_aliases(
    ctx: *mut KotlinContext,
    scope: *mut c_void,
    node: &RawNode,
) {
    if ctx.is_null() || node.is_null() {
        return;
    }
    // SAFETY: The node and descendants borrow the live context's tree.
    let mut pending = vec![unsafe { BorrowedNode::from_root(node) }];
    while let Some(node) = pending.pop() {
        match node.kind().to_bytes() {
            b"function_declaration"
            | b"class_declaration"
            | b"object_declaration"
            | b"lambda_literal"
            | b"anonymous_function" => {}
            b"assignment" => {
                if let Some(left) = assignment_target(node) {
                    // SAFETY: The active scope and assignment name stay live.
                    unsafe {
                        let name = cbm_kotlin_type_node_text(ctx, left.as_raw());
                        if !name.is_null() {
                            cbm_scope_update_callable(scope, name, ptr::null());
                        }
                    }
                }
            }
            _ => {
                // Visit siblings in source order on the LIFO worklist.
                let start = pending.len();
                pending.extend(node.named_children());
                pending[start..].reverse();
            }
        }
    }
}
