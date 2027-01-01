//! Dispatch Kotlin statements in source order through the resolver's handlers.

use std::ffi::{c_char, c_void};

use crate::go_eval::native::Type;
use crate::kotlin_assignments::{
    bare_identifier, cbm_kotlin_bind_assignment,
    cbm_kotlin_invalidate_branch_aliases,
};
use crate::kotlin_for_statement::cbm_kotlin_process_for_statement;
use crate::kotlin_function_declaration::cbm_kotlin_process_local_function;
use crate::kotlin_if_smart_cast::cbm_kotlin_process_if_expression;
use crate::kotlin_lambda::cbm_kotlin_visit_lambda_statement;
use crate::kotlin_trailing_lambda::cbm_kotlin_process_call_with_lambda;
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_eval_expression_type};
use crate::kotlin_type_tests::TypeTests;
use crate::kotlin_when_smart_cast::cbm_kotlin_process_when_expression;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry};

unsafe extern "C" {
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
    fn cbm_kotlin_visit_navigation(
        ctx: *mut KotlinContext,
        navigation: &RawNode,
    );
}

/// # Safety
/// The caller keeps the context, arena, registry, and statement tree live.
/// The slots are the context's own fields and can change in callbacks.
/// Non-null package and module names are live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_process_statement(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    enclosing_func: *mut *const c_char,
    module: *const c_char,
    package: *const c_char,
    it_type: *mut Type,
    this_type: *mut Type,
    statement: &RawNode,
) {
    if statement.is_null() {
        return;
    }
    // SAFETY: The statement borrows the live context's tree.
    let node = unsafe { BorrowedNode::from_root(statement) };
    // SAFETY: The handlers borrow the live context, tree, and context slots.
    unsafe {
        match node.kind().to_bytes() {
            b"statements" | b"block" => {
                cbm_kotlin_visit_block_statements(ctx, statement);
            }
            b"property_declaration" => {
                // The call walker binds the property before walking its initializer.
                cbm_kotlin_resolve_call_child(ctx, statement);
            }
            b"function_declaration" => {
                TypeTests { ctx, arena }.end_casts(*scope, node);
                cbm_kotlin_process_local_function(
                    ctx,
                    arena,
                    scope,
                    enclosing_func,
                    module,
                    package,
                    *this_type,
                    statement,
                );
            }
            b"class_declaration" | b"object_declaration" => {}
            b"if_expression" => {
                cbm_kotlin_process_if_expression(ctx, arena, scope, statement);
                TypeTests { ctx, arena }.bind_after_if(*scope, node);
            }
            b"when_expression" => {
                cbm_kotlin_process_when_expression(ctx, arena, scope, statement)
            }
            b"for_statement" => {
                cbm_kotlin_process_for_statement(ctx, arena, scope, statement)
            }
            b"while_statement" | b"do_while_statement" | b"try_expression" => {
                cbm_kotlin_resolve_call_child(ctx, statement);
                cbm_kotlin_invalidate_branch_aliases(ctx, *scope, statement);
            }
            b"call_expression" => cbm_kotlin_process_call_with_lambda(
                ctx, arena, registry, scope, it_type, this_type, statement,
            ),
            b"navigation_expression" => {
                cbm_kotlin_visit_navigation(ctx, statement)
            }
            b"assignment" => {
                if let Some(lhs) =
                    node.field(c"left").or_else(|| node.named_children().next())
                {
                    if let Some(identifier) = bare_identifier(lhs) {
                        cbm_kotlin_eval_expression_type(
                            ctx,
                            identifier.as_raw(),
                        );
                    } else if lhs.kind() == c"navigation_expression" {
                        cbm_kotlin_visit_navigation(ctx, lhs.as_raw());
                    }
                }
                cbm_kotlin_bind_assignment(ctx, scope, registry, statement);
                cbm_kotlin_resolve_call_child(ctx, statement);
            }
            _ => {
                cbm_kotlin_eval_expression_type(ctx, statement);
                cbm_kotlin_resolve_call_child(ctx, statement);
            }
        }
    }
}

/// # Safety
/// The context and block belong to the live resolver and tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_visit_block_statements(
    ctx: *mut KotlinContext,
    block: &RawNode,
) {
    if block.is_null() {
        return;
    }
    // SAFETY: Each immediate child borrows the live block. The same
    // statement callback handles lambda bodies and regular blocks.
    unsafe {
        for statement in BorrowedNode::from_root(block).named_children() {
            cbm_kotlin_visit_lambda_statement(ctx, statement.as_raw());
        }
    }
}

/// # Safety
/// The context and body node belong to the live resolver and tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_visit_for_body(
    ctx: *mut KotlinContext,
    body: &RawNode,
) {
    // SAFETY: The call walk and type evaluation borrow the same live body.
    unsafe {
        if BorrowedNode::from_root(body).kind() == c"block" {
            cbm_kotlin_visit_block_statements(ctx, body);
        } else {
            cbm_kotlin_resolve_call_child(ctx, body);
            cbm_kotlin_eval_expression_type(ctx, body);
        }
    }
}
