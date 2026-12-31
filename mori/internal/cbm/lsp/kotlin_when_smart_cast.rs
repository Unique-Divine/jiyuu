//! Walk Kotlin `when` entries in their lexical scopes.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::Type;
use crate::kotlin_assignments::cbm_kotlin_invalidate_branch_aliases;
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_parse_type_node,
    cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_kotlin_walk_bind_property(
        ctx: *mut KotlinContext,
        property: &RawNode,
    );
    fn cbm_kotlin_visit_block_statements(
        ctx: *mut KotlinContext,
        block: &RawNode,
    );
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// # Safety
/// The context, arena, and scope are live. The non-null entry borrows the
/// context's tree, and the subject name, when present, points to a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_bind_when_entry(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut c_void,
    subject_name: *const c_char,
    entry: &RawNode,
) {
    if entry.is_null() || subject_name.is_null() {
        return;
    }
    // SAFETY: The entry borrows the caller's live tree.
    let entry = unsafe { BorrowedNode::from_root(entry) };
    // With `is A, is B` or `!is A` the type is still open.
    let mut conditions = entry
        .named_children()
        .filter(|child| child.kind() == c"when_condition");
    let (Some(condition), None) = (conditions.next(), conditions.next()) else {
        return;
    };
    let Some(test) = child_kind(condition, c"type_test") else {
        return;
    };
    let Some(ty) = first_descendant(test, c"type", 2)
        .or_else(|| first_descendant(test, c"user_type", 2))
    else {
        return;
    };
    // SAFETY: The nodes and the subject borrow the live context, and the scope
    // retains arena-owned values.
    unsafe {
        let text = cbm_kotlin_type_node_text(ctx, test.as_raw());
        if text.is_null() || CStr::from_ptr(text).to_bytes().starts_with(b"!") {
            return;
        }
        let narrowed = cbm_kotlin_parse_type_node(ctx, arena, ty.as_raw());
        if !cbm_type_is_unknown(narrowed) {
            cbm_scope_bind(
                scope,
                cbm_arena_strdup(arena, subject_name),
                narrowed,
            );
        }
    }
}

/// # Safety
/// The caller lends a live context and arena, its writable current-scope
/// slot, and a non-null `when` node from the same tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_when_expression(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    node: &RawNode,
) {
    // SAFETY: The context's tree remains live throughout this call.
    let expression = unsafe { BorrowedNode::from_root(node) };
    let subject = child_kind(expression, c"when_subject");
    let variable =
        subject.and_then(|node| child_kind(node, c"variable_declaration"));

    // SAFETY: All callbacks borrow the live context, current scope, and tree.
    unsafe {
        let outer = *scope;
        let mut subject_name = ptr::null();
        if let (Some(subject), Some(variable)) = (subject, variable) {
            // `when (val x = ..)`: only the entries see `x`.
            *scope = cbm_scope_push(arena, outer);
            cbm_kotlin_walk_bind_property(ctx, subject.as_raw());
            if let Some(name) = name_child(variable) {
                subject_name =
                    cbm_kotlin_type_node_text(ctx, name.as_raw()).cast_const();
            }
        } else if let Some(subject) =
            subject.and_then(|subject| subject.named_children().next())
        {
            cbm_kotlin_eval_expression_type(ctx, subject.as_raw());
            if matches!(
                subject.kind().to_bytes(),
                b"identifier" | b"simple_identifier"
            ) {
                subject_name = cbm_kotlin_type_node_text(ctx, subject.as_raw())
                    .cast_const();
            }
        }
        for entry in expression
            .named_children()
            .filter(|child| child.kind() == c"when_entry")
        {
            *scope = cbm_scope_push(arena, *scope);
            cbm_kotlin_bind_when_entry(
                ctx,
                arena,
                *scope,
                subject_name,
                entry.as_raw(),
            );
            if let Some(body) = entry.named_children().last() {
                if body.kind() == c"block" {
                    cbm_kotlin_visit_block_statements(ctx, body.as_raw());
                } else {
                    cbm_kotlin_resolve_call_child(ctx, body.as_raw());
                    cbm_kotlin_eval_expression_type(ctx, body.as_raw());
                }
            }
            *scope = cbm_scope_pop(*scope);
        }
        *scope = outer;
        cbm_kotlin_invalidate_branch_aliases(ctx, *scope, node);
    }
}
