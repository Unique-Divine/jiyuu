//! Bind Kotlin lambda receivers and parameters while walking the lambda body.

use std::ffi::{c_char, c_void};

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_cast_end::mark_block;
use crate::kotlin_declarations::name_child;
use crate::kotlin_expression_nodes::kt_type_qn_of;
use crate::kotlin_trailing_lambda::is_library_type;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    pub(crate) fn cbm_kotlin_visit_lambda_statement(
        ctx: *mut KotlinContext,
        statement: &RawNode,
    );
}

/// # Safety
/// The caller lends the context, arena, current-scope and receiver slots, and
/// a node from its live tree. Callbacks can read or change the slots.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_lambda(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    it_type: *mut Type,
    this_type: *mut Type,
    lambda_this: Type,
    lambda_it: Type,
    lambda: &RawNode,
) {
    if lambda.is_null() {
        return;
    }
    // SAFETY: The lambda borrows the live tree. The context slots and
    // arena-backed bindings stay live across the body callbacks.
    unsafe {
        let lambda = BorrowedNode::from_root(lambda);
        *scope = cbm_scope_push(arena, *scope);
        mark_block(*scope);
        let previous_it = *it_type;
        let previous_this = *this_type;
        // Null keeps the outer type, and the unknown type hides it.
        if !lambda_this.is_null() {
            *this_type = lambda_this;
        }
        if let Some(parameters) = child_kind(lambda, c"lambda_parameters") {
            // `{ p -> }` names what would be `it`. For a block of a library class, such as
            // the one of `forEach`, that type is the collection and not its element.
            let named_it = (parameters.named_child_count() == 1
                && !lambda_it.is_null()
                && !is_library_type(kt_type_qn_of(lambda_it)))
            .then_some(lambda_it);
            for parameter in parameters.named_children() {
                let Some(node) = name_child(parameter) else {
                    continue;
                };
                let name = cbm_kotlin_type_node_text(ctx, node.as_raw());
                if name.is_null() {
                    continue;
                }
                let written = [c"type", c"user_type", c"nullable_type"]
                    .into_iter()
                    .find_map(|kind| child_kind(parameter, kind));
                let ty = written.map_or_else(
                    || named_it.unwrap_or_else(|| cbm_type_unknown()),
                    |node| cbm_kotlin_parse_type_node(ctx, arena, node.as_raw()),
                );
                cbm_scope_bind(*scope, cbm_arena_strdup(arena, name), ty);
            }
        } else if !lambda_it.is_null() {
            *it_type = lambda_it;
            cbm_scope_bind(*scope, c"it".as_ptr(), lambda_it);
        }
        for statement in lambda.indexed_children().filter(|child| {
            child.is_named() && child.kind() != c"lambda_parameters"
        }) {
            cbm_kotlin_visit_lambda_statement(ctx, statement.as_raw());
        }
        *it_type = previous_it;
        *this_type = previous_this;
        *scope = cbm_scope_pop(*scope);
    }
}
