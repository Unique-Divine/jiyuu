//! Walk Java call sites in scope and preserve resolver emission order.

use std::ffi::{CStr, c_int};
use std::ptr::null;

use crate::go_eval::native::Type;
use crate::java_access::{cbm_scope_lookup, cbm_type_is_unknown};
use crate::java_call::{
    CallSink, DispatchView, INVOCATION, cbm_java_dispatch_func,
    cbm_java_resolve_invocation,
};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_lambda::cbm_java_bind_lambda_args;
use crate::java_member_lookup::cbm_registry_lookup_method_by_args;
use crate::java_method::{cbm_java_method_receiver, java_lookup_method};
use crate::java_reference::{
    cbm_java_bind_method_ref_args, cbm_java_resolve_method_reference,
};
use crate::java_statement::{Scope, cbm_scope_push};
use crate::java_type_node::{
    JavaContext, cbm_java_type_node_text, java_resolve_type_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, cbm_registry_lookup_method,
};

const MAX_WALK_DEPTH: c_int = 512;

#[repr(C)]
struct CallWalkState {
    arena: *mut Arena,
    scope: *mut Scope,
    depth: *mut c_int,
}

unsafe extern "C" {
    fn cbm_java_call_sink(ctx: *const JavaContext) -> CallSink;
    fn cbm_java_dispatch_view(ctx: *mut JavaContext) -> DispatchView;
    fn cbm_java_call_walk_state(ctx: *mut JavaContext) -> CallWalkState;
    fn cbm_java_process_walk_statement(ctx: *mut JavaContext, node: &RawNode);
}

fn arity(node: BorrowedNode<'_>) -> c_int {
    node.field(c"arguments")
        .map_or(0, |args| args.named_child_count() as c_int)
}

// The dispatch view and node borrow this native context for the lookup.
unsafe fn lookup_for_arguments(
    ctx: *mut JavaContext,
    view: &DispatchView,
    call: BorrowedNode<'_>,
) -> (*const RegisteredFunc, Type) {
    let Some(name) = call.field(c"name") else {
        return (null(), null());
    };
    // SAFETY: The node, strings, scope and registry remain live through lookup.
    unsafe {
        let name = cbm_java_type_node_text(ctx, name.as_raw());
        if name.is_null() {
            return (null(), null());
        }
        let arity = arity(call);
        let lookup = |owner| java_lookup_method(ctx, owner, name, arity);
        let Some(object) = call.field(c"object") else {
            return (lookup(view.class), null());
        };
        match object.kind().to_bytes() {
            b"super" => {
                let owner = if view.superclass.is_null() {
                    c"java.lang.Object".as_ptr()
                } else {
                    view.superclass
                };
                return (lookup(owner), null());
            }
            b"this" => return (lookup(view.class), null()),
            b"identifier" => {
                let spelling = cbm_java_type_node_text(ctx, object.as_raw());
                if !spelling.is_null()
                    && cbm_type_is_unknown(cbm_scope_lookup(
                        view.scope, spelling,
                    ))
                {
                    let method = lookup(java_resolve_type_name(ctx, spelling));
                    if !method.is_null() {
                        return (method, null());
                    }
                }
            }
            _ => {}
        }
        let receiver = cbm_java_eval_expression_action(
            ctx,
            object.as_raw(),
            Action::Evaluate as c_int,
        );
        (lookup(cbm_java_method_receiver(receiver).qn), receiver)
    }
}

// The node and the native context are live for this constructor lookup.
unsafe fn constructor(
    ctx: *mut JavaContext,
    node: BorrowedNode<'_>,
    sink: &CallSink,
) {
    let Some(ty) = node.field(c"type") else {
        return;
    };
    // SAFETY: The parsed type and registry row borrow the context's arena.
    unsafe {
        let ty = cbm_java_eval_expression_action(
            ctx,
            ty.as_raw(),
            Action::ParseType as c_int,
        );
        let owner = cbm_java_method_receiver(ty).qn;
        if owner.is_null() {
            return;
        }
        let short = CStr::from_ptr(owner)
            .to_bytes()
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(owner, |dot| owner.add(dot + 1));
        let mut method = cbm_registry_lookup_method_by_args(
            sink.registry,
            owner,
            short,
            arity(node),
        );
        if method.is_null() {
            method = cbm_registry_lookup_method(sink.registry, owner, short);
        }
        if method.is_null() {
            sink.resolved(owner, c"lsp_constructor_synth", 0.85, INVOCATION);
        } else {
            sink.resolved(
                cbm_java_dispatch_func(method).name,
                c"lsp_constructor",
                0.95,
                INVOCATION,
            );
        }
    }
}

// The context and its raw slots stay live through recursive calls.
unsafe fn walk(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    depth: *mut c_int,
    limit: c_int,
    node: BorrowedNode<'_>,
) {
    // SAFETY: All frames share the same live depth slot.
    unsafe {
        if *depth >= limit {
            return;
        }
        *depth += 1;
        walk_node(ctx, arena, scope, depth, limit, node);
        *depth -= 1;
    }
}

// The native arena and raw scope slot are live across callbacks into the walk.
unsafe fn walk_node(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    depth: *mut c_int,
    limit: c_int,
    node: BorrowedNode<'_>,
) {
    // SAFETY: The context and tree outlive resolution, and the scope slot
    // stays raw while nested callbacks may mutate it.
    unsafe {
        let child = move |node| walk(ctx, arena, scope, depth, limit, node);
        let kind = node.kind();
        match kind.to_bytes() {
            b"method_reference" => {
                cbm_java_resolve_method_reference(
                    ctx,
                    &cbm_java_call_sink(ctx),
                    node.as_raw(),
                );
                return;
            }
            b"method_invocation" => {
                let view = cbm_java_dispatch_view(ctx);
                let first = view.sink.count();
                cbm_java_resolve_invocation(ctx, &view, node.as_raw());
                view.sink.stamp_since(first, node);

                let (outer, receiver) = lookup_for_arguments(ctx, &view, node);
                if !outer.is_null() {
                    let lambda_mask = cbm_java_bind_lambda_args(
                        ctx,
                        arena,
                        scope,
                        node.as_raw(),
                        outer,
                        receiver,
                    );
                    let reference_mask = cbm_java_bind_method_ref_args(
                        ctx,
                        &view.sink,
                        node.as_raw(),
                        outer,
                    );
                    let handled = lambda_mask | reference_mask;
                    if handled != 0 {
                        if let Some(object) = node.field(c"object") {
                            child(object);
                        }
                        if let Some(args) = node.field(c"arguments") {
                            for (index, argument) in
                                args.named_children().enumerate()
                            {
                                // The binders only mark the first 32 arguments.
                                if handled.checked_shr(index as u32).unwrap_or(0)
                                    & 1
                                    == 0
                                {
                                    child(argument);
                                }
                            }
                        }
                        return;
                    }
                }
            }
            b"object_creation_expression" => {
                let sink = cbm_java_call_sink(ctx);
                let first = sink.count();
                constructor(ctx, node, &sink);
                sink.stamp_since(first, node);
            }
            b"catch_clause" => {
                let saved = *scope;
                *scope = cbm_scope_push(arena, saved);
                cbm_java_process_walk_statement(ctx, node.as_raw());
                node.named_children().for_each(child);
                *scope = saved;
                return;
            }
            _ => {}
        }
        cbm_java_process_walk_statement(ctx, node.as_raw());
        if kind != c"block" {
            node.named_children().for_each(child);
        }
    }
}

/// # Safety
///
/// The caller lends a live context and a node from its current tree,
/// or a null Tree-sitter node.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_resolve_calls_in_node(
    ctx: *mut JavaContext,
    node: &RawNode,
) {
    if node.is_null() {
        return;
    }
    // SAFETY: The context owns the arena and slots used by recursive calls.
    unsafe {
        let state = cbm_java_call_walk_state(ctx);
        walk(
            ctx,
            state.arena,
            state.scope,
            state.depth,
            MAX_WALK_DEPTH,
            BorrowedNode::from_root(node),
        );
    }
}

/// # Safety
///
/// C lends a live context, its arena and mutable slots, and a non-null node
/// from its source tree. Recursive callbacks use the same depth counter.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_walk_calls(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    depth: *mut c_int,
    limit: c_int,
    node: &RawNode,
) {
    // SAFETY: The slots and tree stay live across nested calls.
    unsafe {
        walk(
            ctx,
            arena,
            scope,
            depth,
            limit,
            BorrowedNode::from_root(node),
        )
    };
}
