//! Walk Kotlin `when` entries in their lexical scopes.

use std::ffi::{c_char, c_void};
use std::ptr;

use crate::kotlin_assignments::cbm_kotlin_invalidate_branch_aliases;
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::kotlin_type_tests::{TypeFact, TypeTests};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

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
    if entry.is_null() {
        return;
    }
    // SAFETY: The entry borrows the caller's live tree.
    let entry = unsafe { BorrowedNode::from_root(entry) };
    let tests = TypeTests { ctx, arena };
    // SAFETY: The nodes and the subject borrow the live context.
    unsafe { tests.bind(scope, &entry_facts(tests, subject_name, entry, true)) };
}

/// The conditions of an entry and then its body.
fn parts(entry: BorrowedNode<'_>) -> impl Iterator<Item = BorrowedNode<'_>> {
    entry
        .named_children()
        .filter(|child| !child.kind().to_bytes().ends_with(b"comment"))
}

/// What the conditions of an entry say if it is taken, or if it is not.
///
/// # Safety
/// The entry belongs to the context's tree, and the subject is null or a live
/// C string.
unsafe fn entry_facts(
    tests: TypeTests,
    subject_name: *const c_char,
    entry: BorrowedNode<'_>,
    taken: bool,
) -> Vec<TypeFact> {
    let mut conditions: Vec<_> = parts(entry).collect();
    conditions.pop();
    // A guard or a parse error can also decide whether the entry is taken.
    if conditions
        .iter()
        .any(|node| node.kind() != c"when_condition")
    {
        if !taken {
            return Vec::new();
        }
        conditions.retain(|node| node.kind() == c"when_condition");
    }
    // SAFETY: The conditions belong to the same tree.
    unsafe {
        if !subject_name.is_null() {
            return if conditions.is_empty() {
                Vec::new()
            } else {
                tests.subject_facts(subject_name, &conditions, taken)
            };
        }
        let [condition] = conditions[..] else {
            return Vec::new();
        };
        condition
            .named_children()
            .next()
            .map_or_else(Vec::new, |test| tests.facts(test, taken))
    }
}

/// Visit the body of each entry of a `when` in a scope with its casts.
///
/// # Safety
/// The caller lends a live context and arena, its writable current-scope
/// slot, and a `when` from the same tree.
pub(crate) unsafe fn in_entries<'tree>(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    expression: BorrowedNode<'tree>,
    mut visit: impl FnMut(BorrowedNode<'tree>),
) {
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
        let tests = TypeTests { ctx, arena };
        // An entry runs only if the ones before it were not taken.
        let mut before = Vec::new();
        for entry in expression
            .named_children()
            .filter(|child| child.kind() == c"when_entry")
        {
            *scope = cbm_scope_push(arena, *scope);
            tests.bind(*scope, &before);
            cbm_kotlin_bind_when_entry(
                ctx,
                arena,
                *scope,
                subject_name,
                entry.as_raw(),
            );
            if let Some(body) = parts(entry).last() {
                visit(body);
            }
            *scope = cbm_scope_pop(*scope);
            before.extend(entry_facts(tests, subject_name, entry, false));
        }
        *scope = outer;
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
    // SAFETY: The context's tree remains live throughout this call, and all
    // callbacks borrow it.
    unsafe {
        let expression = BorrowedNode::from_root(node);
        in_entries(ctx, arena, scope, expression, |body| {
            if body.kind() == c"block" {
                cbm_kotlin_visit_block_statements(ctx, body.as_raw());
            } else {
                cbm_kotlin_resolve_call_child(ctx, body.as_raw());
                cbm_kotlin_eval_expression_type(ctx, body.as_raw());
            }
        });
        cbm_kotlin_invalidate_branch_aliases(ctx, *scope, node);
        TypeTests { ctx, arena }.end_casts(*scope, expression);
    }
}
