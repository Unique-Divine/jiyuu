//! Visit PHP body nodes and apply statement and call effects in source order.

use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::php_batch::cbm_php_call_site_view;
use crate::php_callable_sites::{
    is_first_class_callable, reference_leaf, source_bytes,
};
use crate::php_calls::{INVOCATION, REFERENCE, resolve_call};
use crate::php_doc_comments::{cbm_php_bind_doc_tags, cbm_php_clean_doc};
use crate::php_file_walk::cbm_php_visit_file_statement;
use crate::php_names::cbm_php_scope_view;
use crate::php_narrowing::{narrow_assert, narrow_if};
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_scopes::cbm_php_process_function_scope;
use crate::php_statement_bindings::bind_statement;

unsafe extern "C" {
    fn cbm_php_walk_limit(ctx: *mut PhpContext) -> WalkLimit;
    fn cbm_php_body_named_receiver(
        ctx: *mut PhpContext,
        node: &RawNode,
        name: &mut *const c_char,
    ) -> bool;
    fn cbm_php_body_swap_class(
        ctx: *mut PhpContext,
        name: *const c_char,
    ) -> *const c_char;
}

/// # Safety
/// The PHP context and call borrow the live source and output arena.
unsafe fn record_call(ctx: *mut PhpContext, node: &RawNode, reference: bool) {
    if node.is_null() {
        return;
    }
    let call = unsafe { Node::from_root(node) };
    let view = unsafe { cbm_php_call_site_view(ctx) };
    let first = unsafe { view.calls.as_ref() }.map_or(-1, |calls| calls.count);
    let kind = if reference { REFERENCE } else { INVOCATION };
    unsafe { resolve_call(ctx, call.as_raw(), kind) };
    let site = if reference {
        reference_leaf(call, unsafe { source_bytes(view.source, view.len) })
    } else {
        Some(call)
    };
    if let (Some(site), Some(calls)) = (site, unsafe { view.calls.as_mut() })
        && first >= 0
    {
        let span = site.range();
        unsafe { calls.span_from(first, span.start as u32, span.end as u32) };
    }
}

#[repr(C)]
struct WalkLimit {
    depth: *mut c_int,
    limit: c_int,
}

pub(crate) fn arguments<'tree>(
    call: Node<'tree>,
) -> impl Iterator<Item = Node<'tree>> {
    call.field(c"arguments").into_iter().flat_map(|args| {
        args.named_children().map(|arg| {
            if arg.kind() == c"argument" {
                arg.named_children().next().unwrap_or(arg)
            } else {
                arg
            }
        })
    })
}

fn is_closure(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"anonymous_function" | b"arrow_function"
    )
}

struct Walk {
    ctx: *mut PhpContext,
}

impl Walk {
    fn text_matches(&self, node: Node<'_>, accepted: &[&CStr]) -> bool {
        let text = unsafe { cbm_php_node_text(self.ctx, node.as_raw()) };
        !text.is_null() && accepted.contains(&unsafe { CStr::from_ptr(text) })
    }

    fn bind_doc(&self, node: Node<'_>) {
        let raw = unsafe { cbm_php_node_text(self.ctx, node.as_raw()) };
        if raw.is_null()
            || !unsafe { CStr::from_ptr(raw) }
                .to_bytes()
                .starts_with(b"/**")
        {
            return;
        }
        let view = unsafe { cbm_php_scope_view(self.ctx) };
        let cleaned = unsafe { cbm_php_clean_doc(view.arena, raw) };
        if !cleaned.is_null() && !view.scope.is_null() {
            unsafe {
                cbm_php_bind_doc_tags(self.ctx, view.arena, cleaned, false)
            };
        }
    }

    fn rebind_closure(&self, closure: Node<'_>, receiver: Node<'_>) {
        let mut class = ptr::null();
        if unsafe {
            cbm_php_body_named_receiver(self.ctx, receiver.as_raw(), &mut class)
        } {
            unsafe {
                let previous = cbm_php_body_swap_class(self.ctx, class);
                cbm_php_visit_file_statement(self.ctx, closure.as_raw());
                cbm_php_body_swap_class(self.ctx, previous);
            }
        }
    }

    fn bind_inline_closure(&self, call: Node<'_>) {
        let Some(object) = call.field(c"object") else {
            return;
        };
        let Some(name) = call.field(c"name") else {
            return;
        };
        if self.text_matches(name, &[c"bindTo"])
            && (is_closure(object)
                || object.kind() == c"parenthesized_expression")
            && let Some(receiver) = arguments(call).next()
        {
            self.rebind_closure(object, receiver);
        }
    }

    fn bind_static_closure(&self, call: Node<'_>) {
        let Some(scope) = call.field(c"scope") else {
            return;
        };
        let Some(name) = call.field(c"name") else {
            return;
        };
        let closure_class =
            self.text_matches(scope, &[c"Closure", c"\\Closure"]);
        if self.text_matches(name, &[c"bind"]) && closure_class {
            let mut args = arguments(call);
            if let (Some(closure), Some(receiver)) = (args.next(), args.next())
                && is_closure(closure)
            {
                self.rebind_closure(closure, receiver);
            }
        }
    }

    fn visit(&self, node: Node<'_>) {
        let raw = node.as_raw();
        let kind = node.kind().to_bytes();
        match kind {
            b"function_definition"
            | b"function_static_declaration"
            | b"method_declaration"
            | b"anonymous_function"
            | b"arrow_function" => {
                unsafe { cbm_php_process_function_scope(self.ctx, raw) };
                return;
            }
            b"assignment_expression"
            | b"foreach_statement"
            | b"catch_clause" => {
                unsafe { bind_statement(self.ctx, node) };
            }
            b"comment" => self.bind_doc(node),
            b"if_statement" => {
                unsafe { narrow_if(self.ctx, node) };
                return;
            }
            b"function_call_expression"
            | b"member_call_expression"
            | b"nullsafe_member_call_expression"
            | b"scoped_call_expression" => {
                let reference = is_first_class_callable(node);
                unsafe { record_call(self.ctx, raw, reference) };
                if !reference {
                    match kind {
                        b"function_call_expression" => {
                            unsafe { narrow_assert(self.ctx, node) };
                        }
                        b"scoped_call_expression" => {
                            self.bind_static_closure(node)
                        }
                        _ => self.bind_inline_closure(node),
                    }
                }
            }
            _ => {}
        }
        for child in node.children() {
            unsafe { cbm_php_visit_file_statement(self.ctx, child.as_raw()) };
        }
    }
}

/// # Safety
/// The native context holds the current recursion depth and lends the live tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_walk_body_node(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    if !node.is_null() {
        Walk { ctx }.visit(unsafe { Node::from_root(node) });
    }
}

/// # Safety
/// The native context holds the current recursion depth and lends the live
/// tree. The walk restores the prior depth before returning.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_visit_body_rust(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    let WalkLimit { depth, limit } = unsafe { cbm_php_walk_limit(ctx) };
    if unsafe { *depth } >= limit {
        return;
    }
    // Keep the pointer raw across recursive walks of the same context.
    unsafe {
        *depth += 1;
        cbm_php_walk_body_node(ctx, node);
        *depth -= 1;
    }
}
