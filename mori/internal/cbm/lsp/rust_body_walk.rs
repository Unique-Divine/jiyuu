//! Walk Rust function bodies in syntax order and preserve their lexical state.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry};
use crate::node_helpers::cbm_node_text;
use crate::php_names::cbm_arena_sprintf;
use crate::php_scopes::cbm_scope_push;
use crate::rust_call_output::{
    cbm_rust_emit_resolved, cbm_rust_ensure_macro_carrier,
    cbm_rust_map_source_range,
};
use crate::rust_expr_calls::dereference;
use crate::rust_macro_expand::{
    cbm_rust_expand_user_macro, cbm_rust_resolve_macro_args,
    cbm_rust_walk_macro_tokens,
};
use crate::rust_macro_rules::cbm_rust_visible_macro_definition;
use crate::rust_operator::{
    cbm_rust_binop_trait_method, cbm_rust_emit_operator,
};
use crate::rust_statement::{
    TEMPLATE, cbm_rust_bind_pattern, cbm_rust_process_statement,
    cbm_rust_statement_parse_type,
};
use crate::ts_type_text::ffi::cbm_type_tuple;

type Name = *const c_char;
type Scope = *mut c_void;
const SLICE: u32 = 3;
const EVAL_STEP_CAP: c_int = 200_000;

#[repr(C)]
struct BodyView {
    arena: *mut Arena,
    source: Name,
    registry: *const TypeRegistry,
    scope: *mut Scope,
    steps: *mut c_int,
    callable_flow: *mut c_int,
    pending_closure: *mut Type,
    emit_start: *mut u32,
    emit_end: *mut u32,
    macro_origin: *mut u32,
    macro_origin_valid: *mut bool,
    inject_calls: *const c_int,
}

unsafe extern "C" {
    fn cbm_rust_body_view(ctx: *mut c_void) -> BodyView;
    fn cbm_rust_body_call(ctx: *mut c_void, node: &RawNode);
    pub(super) fn cbm_rust_body_eval(ctx: *mut c_void, node: &RawNode) -> Type;
}

fn contains(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len()).any(|span| span == part)
}

/// # Safety
/// The node must borrow its live native tree.
pub(super) unsafe fn ffi_node<'a>(node: &'a Node<'_>) -> &'a RawNode {
    let raw = node.as_raw();
    // SAFETY: The raw node's context and tree pointers are initialized.
    unsafe { ffi_output::written(raw, 1) };
    raw
}

struct Body {
    ctx: *mut c_void,
    view: BodyView,
}

impl Body {
    /// # Safety
    /// The node belongs to the same live source as the walker.
    unsafe fn text(&self, node: Node<'_>) -> Name {
        // SAFETY: The source and arena remain live through the text copy.
        unsafe {
            cbm_node_text(
                self.view.arena.cast(),
                *node.as_raw(),
                self.view.source,
            )
        }
    }

    /// # Safety
    /// The context and call expression belong to the current file.
    unsafe fn call(&self, node: Node<'_>) {
        // SAFETY: The C resolver sees the original borrowed call expression.
        unsafe {
            cbm_rust_body_call(self.ctx, ffi_node(&node));
            let Some(function) = node
                .field(c"function")
                .filter(|node| node.kind() == c"field_expression")
            else {
                return;
            };
            let (Some(value), Some(field)) =
                (function.field(c"value"), function.field(c"field"))
            else {
                return;
            };
            let method = self.text(field);
            if method.is_null()
                || !matches!(
                    CStr::from_ptr(method).to_bytes(),
                    b"map"
                        | b"filter"
                        | b"for_each"
                        | b"find"
                        | b"position"
                        | b"any"
                        | b"all"
                        | b"take_while"
                        | b"skip_while"
                        | b"filter_map"
                        | b"inspect"
                        | b"max_by"
                        | b"min_by"
                        | b"max_by_key"
                        | b"min_by_key"
                        | b"sort_by_key"
                )
            {
                return;
            }
            let receiver = cbm_rust_body_eval(self.ctx, ffi_node(&value));
            let (_, base) = dereference(receiver, true);
            if base.kind == TEMPLATE && base.count > 0 && !base.name.is_null() {
                let head = CStr::from_ptr(base.name).to_bytes();
                if [
                    c"Iterator",
                    c"Vec",
                    c"Option",
                    c"Result",
                    c"HashSet",
                    c"BTreeSet",
                    c"Slice",
                ]
                .iter()
                .any(|part| contains(head, part.to_bytes()))
                {
                    ffi_output::write(self.view.pending_closure, *base.children);
                }
            } else if base.kind == SLICE {
                ffi_output::write(self.view.pending_closure, base.inner);
            }
        }
    }

    /// # Safety
    /// The operands and site belong to the current source tree.
    unsafe fn operator(&self, node: Node<'_>) {
        // SAFETY: The native callbacks borrow the same file and registry.
        unsafe {
            let (operand, method) = if node.kind() == c"binary_expression" {
                let operand = node.field(c"left");
                let method = operand
                    .and_then(|_| {
                        node.children().find(|child| !child.is_named())
                    })
                    .map_or(null(), |operator| {
                        cbm_rust_binop_trait_method(self.text(operator))
                    });
                (operand, method)
            } else {
                (
                    node.field(c"value")
                        .or_else(|| node.named_children().next()),
                    ffi_output::c_str(c"index"),
                )
            };
            if let Some(operand) = operand
                && !method.is_null()
            {
                let ty = cbm_rust_body_eval(self.ctx, ffi_node(&operand));
                cbm_rust_emit_operator(
                    self.ctx,
                    self.view.registry,
                    ty,
                    method,
                    ffi_node(&node),
                    *self.view.inject_calls,
                );
            }
        }
    }

    /// # Safety
    /// The invocation and mutable output state belong to the same resolver.
    unsafe fn macro_calls(&self, node: Node<'_>) {
        // SAFETY: The native callbacks borrow the live invocation and its arena.
        unsafe {
            let range = node.range();
            let (mut start, mut end) = (0, 0);
            let mapped = cbm_rust_map_source_range(
                self.ctx,
                range.start as u32,
                range.end as u32,
                &mut start,
                &mut end,
            );
            let previous_range = (*self.view.emit_start, *self.view.emit_end);
            let previous_origin =
                (*self.view.macro_origin, *self.view.macro_origin_valid);
            ffi_output::write(
                self.view.emit_start,
                if mapped { start } else { 0 },
            );
            ffi_output::write(self.view.emit_end, if mapped { end } else { 0 });
            if mapped {
                ffi_output::write(self.view.macro_origin, start);
                ffi_output::write(self.view.macro_origin_valid, true);
            }
            if let Some(name) = node.field(c"macro") {
                let name = self.text(name);
                if !name.is_null() {
                    let raw = ffi_node(&node);
                    if !cbm_rust_visible_macro_definition(self.ctx, name, raw)
                        .is_null()
                    {
                        cbm_rust_expand_user_macro(self.ctx, name, raw);
                    } else {
                        self.known_macro(node, name);
                    }
                }
            }
            if let Some(args) = node.field(c"arguments") {
                cbm_rust_walk_macro_tokens(self.ctx, ffi_node(&args));
            }
            ffi_output::write(self.view.macro_origin, previous_origin.0);
            ffi_output::write(self.view.macro_origin_valid, previous_origin.1);
            ffi_output::write(self.view.emit_start, previous_range.0);
            ffi_output::write(self.view.emit_end, previous_range.1);
        }
    }

    /// # Safety
    /// The name and node belong to a live invocation in the current file.
    unsafe fn known_macro(&self, node: Node<'_>, name: Name) {
        // SAFETY: The macro name and emitted paths are terminated, live strings.
        unsafe {
            let word = CStr::from_ptr(name).to_bytes();
            let formatting = matches!(
                word,
                b"println"
                    | b"eprintln"
                    | b"print"
                    | b"eprint"
                    | b"format"
                    | b"write"
                    | b"writeln"
            );
            if formatting
                || matches!(
                    word,
                    b"panic"
                        | b"assert"
                        | b"assert_eq"
                        | b"assert_ne"
                        | b"debug_assert"
                        | b"debug_assert_eq"
                        | b"debug_assert_ne"
                        | b"dbg"
                )
            {
                cbm_rust_resolve_macro_args(self.ctx, ffi_node(&node));
            }
            let path: Name = match word {
                _ if formatting => cbm_arena_sprintf(
                    self.view.arena,
                    ffi_output::c_str(c"std.macros.%s"),
                    name,
                ),
                b"vec" => ffi_output::c_str(c"alloc.vec.vec"),
                b"panic" => ffi_output::c_str(c"core.panicking.panic"),
                b"include" => ffi_output::c_str(c"core.macros.include"),
                b"include_str" | b"include_bytes" | b"env" | b"option_env" => {
                    cbm_arena_sprintf(
                        self.view.arena,
                        ffi_output::c_str(c"core.macros.%s"),
                        name,
                    )
                }
                _ => null(),
            };
            if !path.is_null() {
                cbm_rust_emit_resolved(
                    self.ctx,
                    path,
                    ffi_output::c_str(c"lsp_macro"),
                    0.85,
                    null(),
                );
                cbm_rust_ensure_macro_carrier(self.ctx, name, path);
            }
        }
    }

    /// # Safety
    /// The pattern and its assigned expression borrow this body.
    unsafe fn bind_pattern_value(&self, node: Node<'_>) {
        // SAFETY: Both borrowed children follow the node's lifetime.
        unsafe {
            if let (Some(pattern), Some(value)) =
                (node.field(c"pattern"), node.field(c"value"))
            {
                let ty = cbm_rust_body_eval(self.ctx, ffi_node(&value));
                cbm_rust_bind_pattern(self.ctx, ffi_node(&pattern), ty);
            }
        }
    }

    /// # Safety
    /// The loop and scope belong to the current file.
    unsafe fn for_binding(&self, node: Node<'_>) {
        // SAFETY: The expression and native type views stay live through the bind.
        unsafe {
            let (Some(pattern), Some(value)) =
                (node.field(c"pattern"), node.field(c"value"))
            else {
                return;
            };
            let ty = cbm_rust_body_eval(self.ctx, ffi_node(&value));
            let (_, base) = dereference(ty, false);
            let mut element = cbm_type_unknown();
            if base.kind == SLICE {
                element = base.inner;
            } else if base.kind == TEMPLATE && !base.name.is_null() {
                let name = CStr::from_ptr(base.name).to_bytes();
                if base.count > 0
                    && [c"Vec", c"Iterator", c"Range"]
                        .iter()
                        .any(|part| contains(name, part.to_bytes()))
                {
                    element = *base.children;
                }
                if base.count > 1
                    && (contains(name, b"HashMap")
                        || contains(name, b"BTreeMap"))
                {
                    let pair = [*base.children, *base.children.add(1)];
                    ffi_output::written(pair.as_ptr(), pair.len());
                    element =
                        cbm_type_tuple(self.view.arena.cast(), pair.as_ptr(), 2);
                }
            }
            cbm_rust_bind_pattern(self.ctx, ffi_node(&pattern), element);
        }
    }

    /// # Safety
    /// The closure, context, and pending type remain live through binding.
    unsafe fn closure(&self, node: Node<'_>) {
        // SAFETY: The context lends the initialized closure state.
        unsafe {
            let hint = *self.view.pending_closure;
            ffi_output::write(self.view.pending_closure, null());
            if let Some(params) = node.field(c"parameters") {
                for (index, param) in params.named_children().enumerate() {
                    let mut pattern = param;
                    let mut bound = if index == 0 && !hint.is_null() {
                        hint
                    } else {
                        cbm_type_unknown()
                    };
                    if param.kind() == c"parameter" {
                        pattern = param.field(c"pattern").unwrap_or(param);
                        if let Some(annotation) = param.field(c"type") {
                            bound = cbm_rust_statement_parse_type(
                                self.ctx,
                                ffi_node(&annotation),
                            );
                        }
                    }
                    cbm_rust_bind_pattern(self.ctx, ffi_node(&pattern), bound);
                }
            }
        }
    }

    /// # Safety
    /// This node must borrow the resolver's active source.
    unsafe fn walk(&self, node: Node<'_>) {
        // SAFETY: Tree descendants and mutable native state remain live in this call.
        unsafe {
            if *self.view.steps > EVAL_STEP_CAP {
                return;
            }
            ffi_output::write(self.view.steps, *self.view.steps + 1);
            let kind = node.kind().to_bytes();
            cbm_rust_process_statement(self.ctx, ffi_node(&node));
            match kind {
                b"call_expression" => self.call(node),
                b"binary_expression" | b"index_expression" => {
                    self.operator(node)
                }
                b"macro_invocation" => {
                    self.macro_calls(node);
                    return;
                }
                _ => {}
            }

            let push_scope = matches!(
                kind,
                b"block"
                    | b"if_expression"
                    | b"if_let_expression"
                    | b"while_expression"
                    | b"while_let_expression"
                    | b"for_expression"
                    | b"match_arm"
                    | b"closure_expression"
            );
            let uncertain_flow = !matches!(kind, b"block")
                && (push_scope || kind == b"loop_expression");
            let previous_scope = *self.view.scope;
            if push_scope {
                ffi_output::write(
                    self.view.scope,
                    cbm_scope_push(self.view.arena, previous_scope),
                );
            }
            if uncertain_flow {
                ffi_output::write(
                    self.view.callable_flow,
                    *self.view.callable_flow + 1,
                );
            }
            match kind {
                b"if_let_expression" | b"while_let_expression" => {
                    self.bind_pattern_value(node)
                }
                b"if_expression" | b"while_expression" => {
                    if let Some(condition) = node.field(c"condition") {
                        match condition.kind().to_bytes() {
                            b"let_condition" => {
                                self.bind_pattern_value(condition)
                            }
                            b"let_chain" => {
                                for binding in condition
                                    .named_children()
                                    .filter(|child| {
                                        child.kind() == c"let_condition"
                                    })
                                    .take(8)
                                {
                                    self.bind_pattern_value(binding);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                b"for_expression" => self.for_binding(node),
                b"closure_expression" => self.closure(node),
                _ => {}
            }
            if node.child_count() != 0 {
                for child in node.children() {
                    self.walk(child);
                }
            }
            if push_scope {
                ffi_output::write(self.view.scope, previous_scope);
            }
            if uncertain_flow {
                ffi_output::write(
                    self.view.callable_flow,
                    *self.view.callable_flow - 1,
                );
            }
        }
    }
}

/// # Safety
/// The native context and node must borrow the same live source.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_resolve_body(
    ctx: *mut c_void,
    node: &RawNode,
) {
    if ctx.is_null() || node.is_null() {
        return;
    }
    // SAFETY: The caller lends the native context and a root in the active file.
    unsafe {
        Body {
            ctx,
            view: cbm_rust_body_view(ctx),
        }
        .walk(Node::from_root(node))
    };
}
