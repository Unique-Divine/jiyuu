//! Resolve Java method and constructor references.

use std::ffi::{CStr, c_int};
use std::ptr::null;

use crate::go_eval::native::{TypeView, view_type};
use crate::java_call::{CallSink, cbm_java_dispatch_func};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_lambda::sam_arity;
use crate::java_method::{
    cbm_java_method_receiver, cbm_java_method_signature, java_lookup_method,
};
use crate::java_type_node::{
    JavaContext, cbm_java_type_node_text, java_resolve_type_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, cbm_arena_strndup, cbm_registry_lookup_method,
};

// The caller lends the native function and its arena-owned signature.
unsafe fn expected_arity(
    function: *const RegisteredFunc,
    index: usize,
) -> Option<c_int> {
    // SAFETY: The signature view and its terminated parameter list remain
    // live in the registry. The iterator stops at the declared count.
    unsafe {
        let TypeView::Function(signature) =
            view_type(cbm_java_method_signature(function))
        else {
            return None;
        };
        let parameter = signature.params().nth(index)?;
        let name = cbm_java_method_receiver(parameter).qn;
        if name.is_null() {
            return None;
        }
        sam_arity(CStr::from_ptr(name).to_bytes())
    }
}

// The context, sink, tree, and optional outer function belong to the same
// native resolution walk. Text and registry names stay live in that walk.
unsafe fn resolve(
    ctx: *mut JavaContext,
    sink: &CallSink,
    node: BorrowedNode<'_>,
    outer: *const RegisteredFunc,
    index: usize,
) {
    // SAFETY: Node text, type lookup, and emission borrow the live context.
    unsafe {
        let mut named = node.named_children();
        let Some(lhs) = named.next() else { return };
        let text =
            |node: BorrowedNode<'_>| cbm_java_type_node_text(ctx, node.as_raw());
        let nonempty_name = |site| {
            let name = text(site);
            (!name.is_null() && *name != 0).then_some((name, site))
        };
        let reference = named.last().and_then(nonempty_name).or_else(|| {
            node.children().find_map(|child| {
                if child.kind() == c"new" {
                    // Usage extraction records the type leaf for Type::new.
                    Some((c"new".as_ptr(), lhs))
                } else if child.kind() == c"identifier" && !child.same_as(lhs) {
                    nonempty_name(child)
                } else {
                    None
                }
            })
        });
        let Some((name, site)) = reference else {
            return;
        };
        let arity = expected_arity(outer, index);
        let lhs_is_type = matches!(
            lhs.kind().to_bytes(),
            b"type_identifier" | b"scoped_type_identifier" | b"generic_type"
        );
        let owner = if lhs_is_type {
            let spelling = text(lhs);
            if spelling.is_null() {
                null()
            } else {
                let bare = CStr::from_ptr(spelling)
                    .to_bytes()
                    .iter()
                    .position(|&byte| byte == b'<')
                    .map_or(spelling, |end| {
                        cbm_arena_strndup(sink.arena.cast(), spelling, end)
                            .cast_const()
                    });
                let owner = java_resolve_type_name(ctx, bare);
                if owner.is_null() { spelling } else { owner }
            }
        } else {
            let ty = cbm_java_eval_expression_action(
                ctx,
                lhs.as_raw(),
                Action::Evaluate as c_int,
            );
            cbm_java_method_receiver(ty).qn
        };
        if owner.is_null() {
            sink.reference(name, Err(c"method_reference_unknown_lhs"), site);
            return;
        }

        if CStr::from_ptr(name) == c"new" {
            let short = CStr::from_ptr(owner)
                .to_bytes()
                .iter()
                .rposition(|&byte| byte == b'.')
                .map_or(owner, |dot| owner.add(dot + 1));
            let constructor =
                cbm_registry_lookup_method(sink.registry, owner, short);
            let callee = if constructor.is_null() {
                null()
            } else {
                cbm_java_dispatch_func(constructor).name
            };
            if callee.is_null() {
                sink.reference(
                    owner,
                    Err(c"method_reference_constructor_not_materialized"),
                    site,
                );
            } else {
                sink.reference(callee, Ok(c"lsp_method_ref_ctor"), site);
            }
            return;
        }

        let lookup = |arity| java_lookup_method(ctx, owner, name, arity);
        let mut method = null();
        if let Some(arity) = arity {
            method = lookup(arity);
            if method.is_null() && arity > 0 && lhs_is_type {
                method = lookup(arity - 1);
            }
        }
        if method.is_null() {
            method = lookup(0);
        }
        if method.is_null() {
            sink.reference(
                sink.qualified(owner, name),
                Err(c"method_reference_no_match"),
                site,
            );
        } else {
            sink.reference(
                cbm_java_dispatch_func(method).name,
                Ok(c"lsp_method_ref"),
                site,
            );
        }
    }
}

/// # Safety
///
/// C lends its live file context, call sink, and non-null reference node.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_resolve_method_reference(
    ctx: *mut JavaContext,
    sink: &CallSink,
    node: &RawNode,
) {
    // SAFETY: The source tree and the sink stay live during resolution.
    unsafe { resolve(ctx, sink, BorrowedNode::from_root(node), null(), 0) };
}

/// # Safety
///
/// C lends the file context, its call sink and tree, and the optional
/// registry row selected for this call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_bind_method_ref_args(
    ctx: *mut JavaContext,
    sink: &CallSink,
    call: &RawNode,
    outer: *const RegisteredFunc,
) -> u32 {
    if outer.is_null() {
        return 0;
    }
    // SAFETY: Nodes and the borrowed registry row remain live for the walk.
    unsafe {
        let call = BorrowedNode::from_root(call);
        let Some(args) = call.field(c"arguments") else {
            return 0;
        };
        let mut handled = 0;
        for (index, arg) in args.named_children().take(32).enumerate() {
            if arg.kind() == c"method_reference" {
                resolve(ctx, sink, arg, outer, index);
                handled |= 1 << index;
            }
        }
        handled
    }
}
