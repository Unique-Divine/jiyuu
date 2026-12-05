//! Bind Java statement types and walk lexical block scopes.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::{Type, TypeView, cbm_type_unknown, view_type};
use crate::java_access::cbm_type_is_unknown;
use crate::java_call_walk::cbm_java_resolve_calls_in_node;
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_method::cbm_java_method_receiver;
use crate::java_type_node::{JavaContext, cbm_java_type_node_text};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

pub(crate) type Scope = *mut c_void;
const MAX_STATEMENT_DEPTH: c_int = 256;

#[repr(C)]
struct StatementState {
    arena: *mut Arena,
    scope: *mut Scope,
    depth: *mut c_int,
}

unsafe extern "C" {
    pub(crate) fn cbm_scope_push(arena: *mut Arena, current: Scope) -> Scope;
    pub(crate) fn cbm_scope_bind(scope: Scope, name: *const c_char, ty: Type);
    fn cbm_java_statement_state(ctx: *mut JavaContext) -> StatementState;
}

/// # Safety
///
/// C lends a live context and a node from its current tree, or a null
/// Tree-sitter node.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn java_process_statement(
    ctx: *mut JavaContext,
    node: RawNode,
) {
    if node.is_null() {
        return;
    }
    // SAFETY: The context's arena and slots stay live through nested calls.
    unsafe {
        let state = cbm_java_statement_state(ctx);
        process_statement_guarded(
            ctx,
            state.arena,
            state.scope,
            &node,
            state.depth,
        );
    }
}

/// # Safety
///
/// The context and child's source tree stay live during statement and call processing.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_process_block_child(
    ctx: *mut JavaContext,
    node: &RawNode,
) {
    // SAFETY: Both operations borrow the same live context and tree.
    unsafe {
        java_process_statement(ctx, *node);
        cbm_java_resolve_calls_in_node(ctx, node);
    }
}

/// # Safety
///
/// The context and arena stay live. The scope slot belongs to the context
/// and can be mutated by callbacks. The node borrows the live tree.
pub(crate) unsafe fn process_block(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    node: &RawNode,
) {
    // SAFETY: Use the raw scope slot across callbacks that can change it.
    unsafe {
        let saved = *scope;
        *scope = cbm_scope_push(arena, saved);
        for child in BorrowedNode::from_root(node)
            .indexed_children()
            .filter(|child| child.is_named())
        {
            cbm_java_process_block_child(ctx, child.as_raw());
        }
        *scope = saved;
    }
}

/// # Safety
///
/// The caller lends a live context, arena, scope and depth slots, and a non-null
/// node from the current tree.
unsafe fn process_statement_guarded(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    node: &RawNode,
    depth: *mut c_int,
) {
    // SAFETY: A nested block can reenter through C and change these slots.
    unsafe {
        if *depth >= MAX_STATEMENT_DEPTH {
            return;
        }
        *depth += 1;
        process_statement(ctx, arena, scope, node);
        *depth -= 1;
    }
}

/// # Safety
///
/// The caller lends a live context, arena, and scope slot. The node belongs to its
/// live tree, and the caller has already applied the statement depth guard.
unsafe fn process_statement(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    node: &RawNode,
) {
    // SAFETY: The tree, context and arena stay live during nested processing.
    unsafe {
        let raw = node;
        let node = BorrowedNode::from_root(raw);
        let text = |child: Option<BorrowedNode<'_>>| {
            child.map_or(null(), |child| {
                cbm_java_type_node_text(ctx, child.as_raw())
            })
        };
        let run = |child: BorrowedNode<'_>, action: Action| {
            cbm_java_eval_expression_action(ctx, child.as_raw(), action as c_int)
        };
        let parse = |child: Option<BorrowedNode<'_>>| {
            child.map_or_else(
                || cbm_type_unknown(),
                |child| run(child, Action::ParseType),
            )
        };
        let is_var = |child: Option<BorrowedNode<'_>>| {
            let name =
                text(child.filter(|child| child.kind() == c"type_identifier"));
            !name.is_null() && CStr::from_ptr(name) == c"var"
        };
        let bind = |name, ty: Type| {
            cbm_scope_bind(
                *scope,
                name,
                if ty.is_null() { cbm_type_unknown() } else { ty },
            );
        };
        let ty = node.field(c"type");
        match node.kind().to_bytes() {
            b"local_variable_declaration" => {
                let declared = parse(ty);
                let inferred = is_var(ty) || cbm_type_is_unknown(declared);
                for child in node
                    .named_children()
                    .filter(|child| child.kind() == c"variable_declarator")
                {
                    let name = text(child.field(c"name"));
                    if name.is_null() {
                        continue;
                    }
                    let ty = match child.field(c"value") {
                        Some(value) if inferred => run(value, Action::Evaluate),
                        _ => declared,
                    };
                    bind(name, ty);
                }
            }
            b"enhanced_for_statement" => {
                let name = text(node.field(c"name"));
                if name.is_null() {
                    return;
                }
                let mut element = if is_var(ty) {
                    cbm_type_unknown()
                } else {
                    parse(ty)
                };
                if cbm_type_is_unknown(element)
                    && let Some(value) = node.field(c"value")
                {
                    let iterable = run(value, Action::Evaluate);
                    if let TypeView::Slice(item) = view_type(iterable) {
                        element = item;
                    } else {
                        let receiver = cbm_java_method_receiver(iterable);
                        if receiver.arg_count > 0
                            && !receiver.args.is_null()
                            && !(*receiver.args).is_null()
                        {
                            element = *receiver.args;
                        }
                    }
                }
                bind(name, element);
            }
            b"block" => process_block(ctx, arena, scope, raw),
            b"resource" => {
                let name = text(node.field(c"name"));
                if name.is_null() {
                    return;
                }
                let mut resource = if is_var(ty) {
                    cbm_type_unknown()
                } else {
                    parse(ty)
                };
                if cbm_type_is_unknown(resource)
                    && let Some(value) = node.field(c"value")
                {
                    resource = run(value, Action::Evaluate);
                }
                bind(name, resource);
            }
            b"catch_clause" => {
                let Some(formal) = node.field(c"parameter").or_else(|| {
                    node.named_children()
                        .find(|child| child.kind() == c"catch_formal_parameter")
                }) else {
                    return;
                };
                let ty = formal.field(c"type").or_else(|| {
                    formal
                        .named_children()
                        .find(|child| child.kind() == c"catch_type")
                });
                let name = text(formal.field(c"name"));
                if name.is_null() {
                    return;
                }
                let member = ty.and_then(|ty| {
                    (ty.kind() == c"catch_type")
                        .then(|| ty.named_children().next())
                        .flatten()
                });
                bind(name, parse(member.or(ty)));
            }
            _ => {}
        }
    }
}
