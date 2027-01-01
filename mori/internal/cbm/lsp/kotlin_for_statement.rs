//! Resolve the iterator protocol and lexical scope for Kotlin `for` statements.

use std::ffi::{c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_assignments::cbm_kotlin_invalidate_branch_aliases;
use crate::kotlin_declarations::name_child;
use crate::kotlin_expression_nodes::{
    cbm_kotlin_registered_func_qn, kotlin_lookup_method, kt_type_qn_of,
};
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::kotlin_type_tests::TypeTests;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_emit_iterator_call(
        ctx: *mut KotlinContext,
        qn: *const c_char,
        site: &RawNode,
    );
    fn cbm_kotlin_visit_for_body(ctx: *mut KotlinContext, body: &RawNode);
}

/// # Safety
/// The caller lends a live context and arena, a writable slot for the
/// context's current scope, and a loop node from its tree. The scope slot
/// can be read or changed by resolver callbacks.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_for_statement(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    node: &RawNode,
) {
    // SAFETY: The loop node borrows the caller's live tree.
    let node = unsafe { BorrowedNode::from_root(node) };
    let loop_var = node
        .named_children()
        .find(|child| child.kind() == c"variable_declaration");
    let iterable = node
        .field(c"iterable")
        .or_else(|| node.named_children().nth(1));
    // SAFETY: The callbacks use the borrowed context, arena, scope, and tree.
    unsafe {
        if let Some(iterable) = iterable {
            let ty = cbm_kotlin_eval_expression_type(ctx, iterable.as_raw());
            let class = if cbm_type_is_unknown(ty) {
                ptr::null()
            } else {
                kt_type_qn_of(ty)
            };
            if !class.is_null() {
                for method in [c"iterator", c"hasNext", c"next"] {
                    let found =
                        kotlin_lookup_method(ctx, class, method.as_ptr());
                    if !found.is_null() {
                        let qn = cbm_kotlin_registered_func_qn(found);
                        if !qn.is_null() {
                            cbm_kotlin_emit_iterator_call(
                                ctx,
                                qn,
                                node.as_raw(),
                            );
                        }
                    }
                }
            }
        }

        // A later round sees what the body assigns.
        TypeTests { ctx, arena }.end_casts(*scope, node);
        *scope = cbm_scope_push(arena, *scope);
        if let Some(id) = loop_var.and_then(name_child) {
            let name = cbm_kotlin_type_node_text(ctx, id.as_raw());
            if !name.is_null() {
                cbm_scope_bind(
                    *scope,
                    cbm_arena_strdup(arena, name),
                    cbm_type_unknown(),
                );
            }
        }
        if let Some(body) = node.named_children().last() {
            cbm_kotlin_visit_for_body(ctx, body.as_raw());
        }
        *scope = cbm_scope_pop(*scope);
        cbm_kotlin_invalidate_branch_aliases(ctx, *scope, node.as_raw());
    }
}
