//! C-family implicit and operator calls, and scope while walking child calls.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::c_member_lookup::{FunctionRow, type_name};
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, write, written};
use crate::go_eval::native::{TYPE_NAMED, Type};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::Scope;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, RegisteredFunc, cbm_arena_sprintf};

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;
type Function = *const RegisteredFunc;
type Walk = unsafe extern "C" fn(*mut c_void, *const RawNode);

#[repr(C)]
struct Context {
    ast: Ast,
    cpp: bool,
    scope: *mut *mut Scope,
    fp_count: *mut c_int,
    control_depth: *mut c_int,
    parse_decl: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
    member_arity:
        unsafe extern "C" fn(*mut c_void, Name, Name, c_int) -> Function,
    binary: unsafe extern "C" fn(*mut c_void, Name, Type, Type) -> Function,
    unary: unsafe extern "C" fn(*mut c_void, Name, Type) -> Function,
    emit:
        unsafe extern "C" fn(*mut c_void, Name, Name, Name, f32, *const RawNode),
    push_scope: unsafe extern "C" fn(*mut Arena, *mut Scope) -> *mut Scope,
    pop_scope: unsafe extern "C" fn(*mut Scope) -> *mut Scope,
    bind: unsafe extern "C" fn(*mut Scope, Name, Type),
    statement: Walk,
    walk: Walk,
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> Function;
}

fn type_node(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"type_identifier" | b"scoped_type_identifier" | b"template_type"
    )
}

unsafe fn leaf_after(name: Name, separator: u8) -> Name {
    // SAFETY: name is a complete C string, and the returned suffix has the same terminator.
    unsafe {
        let separator = libc::strrchr(name, separator.into());
        if separator.is_null() {
            name
        } else {
            separator.add(1)
        }
    }
}

impl Context {
    unsafe fn emit(
        &self,
        site: Option<Node<'_>>,
        target: Name,
        strategy: &CStr,
        confidence: f32,
    ) {
        // SAFETY: Native output consumes a marked site and terminated names.
        unsafe {
            let site = site.as_ref().map_or(&RawNode::NULL, Node::as_raw);
            written(site, 1);
            (self.emit)(
                self.ast.native,
                target,
                null(),
                c_str(strategy),
                confidence,
                site,
            );
        }
    }

    unsafe fn method(
        &self,
        method: Function,
        site: Node<'_>,
        strategy: &CStr,
        confidence: f32,
    ) {
        // SAFETY: C lends the selected registry row for immediate emission.
        unsafe {
            if let Some(method) = method.cast::<FunctionRow>().as_ref() {
                self.emit(Some(site), method.qualified, strategy, confidence);
            }
        }
    }

    unsafe fn ctor(
        &self,
        name: Name,
        leaf: Name,
        site: Option<Node<'_>>,
        strategy: &CStr,
        confidence: f32,
    ) {
        // SAFETY: The arena owns the formatted target and borrows complete C strings.
        unsafe {
            let target =
                cbm_arena_sprintf(self.ast.arena, c_str(c"%s.%s"), name, leaf);
            self.emit(site, target, strategy, confidence);
        }
    }

    unsafe fn declaration(&self, node: Node<'_>) {
        // SAFETY: Native callbacks borrow declaration sites and expose arena types.
        unsafe {
            let mut decl_type = None;
            for child in named(node) {
                if decl_type.is_none() && type_node(child) {
                    decl_type = Some(self.ast.parse(Some(child)));
                }
                if let Some(ty) = decl_type
                    && child.kind() == c"init_declarator"
                    && child.field(c"value").is_some_and(|value| {
                        matches!(
                            value.kind().to_bytes(),
                            b"argument_list" | b"initializer_list"
                        )
                    })
                {
                    let name = type_name(ty);
                    if !name.is_null() {
                        let colon = libc::strrchr(name, b':'.into());
                        let leaf = if colon.is_null() {
                            leaf_after(name, b'.')
                        } else {
                            colon.add(1)
                        };
                        self.ctor(name, leaf, None, c"lsp_constructor", 0.90);
                    }
                }
            }
            written(node.as_raw(), 1);
            let ty = (self.parse_decl)(self.ast.native, node.as_raw());
            if ty.is_null() || (*ty).kind != TYPE_NAMED {
                return;
            }
            for child in
                named(node).filter(|child| child.kind() == c"init_declarator")
            {
                let Some(value) = child.field(c"value").filter(|value| {
                    !matches!(
                        value.kind().to_bytes(),
                        b"argument_list" | b"initializer_list"
                    )
                }) else {
                    continue;
                };
                let value_type = self.ast.eval(Some(value));
                let value = type_name(c_simplify_type(
                    self.ast.native,
                    value_type,
                    false,
                ));
                let name = type_name(ty);
                if !name.is_null()
                    && !value.is_null()
                    && libc::strcmp(name, value) == 0
                {
                    self.ctor(
                        name,
                        leaf_after(name, b'.'),
                        Some(node),
                        c"lsp_copy_constructor",
                        0.85,
                    );
                }
            }
        }
    }

    unsafe fn new_call(&self, node: Node<'_>) {
        // SAFETY: The AST and its parsed types are borrowed from C.
        unsafe {
            if let Some(ty) = node
                .field(c"type")
                .or_else(|| named(node).find(|&child| type_node(child)))
            {
                let name = type_name(self.ast.parse(Some(ty)));
                if !name.is_null() {
                    self.ctor(
                        name,
                        leaf_after(name, b'.'),
                        Some(node),
                        c"lsp_constructor",
                        0.95,
                    );
                }
            }
        }
    }

    unsafe fn delete_call(&self, node: Node<'_>) {
        // SAFETY: The C resolver lends its operand type and method registry.
        unsafe {
            let operand =
                node.field(c"argument").or_else(|| node.named_child(0));
            if let Some(operand) = operand {
                let ty = self.ast.eval(Some(operand));
                let name = type_name(c_simplify_type(self.ast.native, ty, true));
                if !name.is_null() {
                    let destructor = cbm_arena_sprintf(
                        self.ast.arena,
                        c_str(c"~%s"),
                        leaf_after(name, b'.'),
                    );
                    let method = (self.member_arity)(
                        self.ast.native,
                        name,
                        destructor,
                        0,
                    );
                    self.method(method, node, c"lsp_destructor", 0.90);
                }
            }
        }
    }

    unsafe fn binary_call(&self, node: Node<'_>, compound: bool) {
        // SAFETY: Native resolution borrows live AST nodes, types, and names.
        unsafe {
            let (Some(left), Some(right)) =
                (node.field(c"left"), node.field(c"right"))
            else {
                return;
            };
            let lhs = self.ast.eval(Some(left));
            let rhs = self.ast.eval(Some(right));
            let base = c_simplify_type(self.ast.native, lhs, false);
            let Some(op) =
                node.indexed_children().find(|child| !child.is_named())
            else {
                return;
            };
            let token = self.ast.text(op);
            if token.is_null() {
                return;
            }
            if compound
                && !matches!(
                    CStr::from_ptr(token).to_bytes(),
                    b"+="
                        | b"-="
                        | b"*="
                        | b"/="
                        | b"%="
                        | b"<<="
                        | b">>="
                        | b"&="
                        | b"|="
                        | b"^="
                )
            {
                return;
            }
            let op =
                cbm_arena_sprintf(self.ast.arena, c_str(c"operator%s"), token);
            let name = type_name(base);
            let member = if name.is_null() {
                null()
            } else if compound {
                (self.member_arity)(self.ast.native, name, op, 1)
            } else {
                c_lookup_member(self.ast.native, name, op)
            };
            if member.is_null() {
                let candidate = (self.binary)(self.ast.native, op, lhs, rhs);
                self.method(candidate, node, c"lsp_operator_adl", 0.90);
            } else {
                self.method(member, node, c"lsp_operator", 0.90);
            }
        }
    }

    unsafe fn indexed_operator(&self, node: Node<'_>, arrow: bool) {
        // SAFETY: C lends the receiver's type and registry for this lookup.
        unsafe {
            let receiver = node.field(c"argument");
            if arrow {
                let member = node.field(c"field");
                let is_arrow = node
                    .indexed_children()
                    .filter(|child| !child.is_named())
                    .any(|child| {
                        let token = self.ast.text(child);
                        !token.is_null()
                            && libc::strcmp(token, c_str(c"->")) == 0
                    });
                if !is_arrow || member.is_none() {
                    return;
                }
            }
            if let Some(receiver) = receiver {
                let ty = self.ast.eval(Some(receiver));
                let name =
                    type_name(c_simplify_type(self.ast.native, ty, false));
                if !name.is_null() {
                    let (op, arity) = if arrow {
                        (c"operator->", 0)
                    } else {
                        (c"operator[]", 1)
                    };
                    let method = (self.member_arity)(
                        self.ast.native,
                        name,
                        c_str(op),
                        arity,
                    );
                    self.method(method, node, c"lsp_operator", 0.90);
                }
            }
        }
    }

    unsafe fn unary_call(&self, node: Node<'_>, update: bool) {
        // SAFETY: The operand, operator token, and lookup results remain live.
        unsafe {
            let Some(operand) =
                node.field(c"argument").or_else(|| node.field(c"operand"))
            else {
                return;
            };
            let ty = self.ast.eval(Some(operand));
            let name = type_name(c_simplify_type(self.ast.native, ty, false));
            if name.is_null() {
                return;
            }
            let Some((op_node, token)) = node
                .indexed_children()
                .filter(|child| !child.is_named())
                .find_map(|child| {
                    let token = self.ast.text(child);
                    (!token.is_null()).then_some((child, token))
                })
            else {
                return;
            };
            let op = match CStr::from_ptr(token).to_bytes() {
                b"*" => c"operator*",
                b"-" => c"operator-",
                b"++" => c"operator++",
                b"--" => c"operator--",
                b"!" => c"operator!",
                _ => return,
            };
            let arity = if update && op_node.range().start >= operand.range().end
            {
                1
            } else {
                0
            };
            let method =
                (self.member_arity)(self.ast.native, name, c_str(op), arity);
            if !method.is_null() {
                self.method(method, node, c"lsp_operator", 0.90);
            } else if arity == 0 {
                let method = (self.unary)(self.ast.native, c_str(op), ty);
                self.method(method, node, c"lsp_operator_adl", 0.90);
            }
        }
    }

    unsafe fn conversion(&self, node: Node<'_>) {
        // SAFETY: C lends the condition and registry, and owns the emitted row.
        unsafe {
            if let Some(mut condition) = node.field(c"condition") {
                if condition.kind() == c"condition_clause"
                    && condition.named_child_count() == 1
                {
                    let Some(inner) = condition.named_child(0) else {
                        return;
                    };
                    condition = inner;
                }
                let ty = self.ast.eval(Some(condition));
                let name =
                    type_name(c_simplify_type(self.ast.native, ty, false));
                if !name.is_null() {
                    let method = c_lookup_member(
                        self.ast.native,
                        name,
                        c_str(c"operator bool"),
                    );
                    self.method(method, node, c"lsp_conversion", 0.85);
                }
            }
        }
    }

    unsafe fn capture(&self, node: Node<'_>) {
        // SAFETY: The capture nodes and C scope remain live while binding each name.
        unsafe {
            let Some(captures) = named(node)
                .find(|child| child.kind() == c"lambda_capture_specifier")
            else {
                return;
            };
            for capture in named(captures)
                .filter(|child| child.kind() == c"lambda_capture_initializer")
            {
                let mut name = capture.field(c"name");
                let mut value = capture.field(c"value");
                if name.is_none() && capture.named_child_count() >= 2 {
                    name = capture.named_child(0);
                    value = capture.named_child(1);
                }
                if let (Some(name), Some(value)) = (name, value) {
                    let name = self.ast.text(name);
                    let ty = self.ast.eval(Some(value));
                    if !name.is_null() && !cbm_type_is_unknown(ty) {
                        (self.bind)(self.scope.read(), name, ty);
                    }
                }
            }
        }
    }

    unsafe fn visit(&self, callback: Walk, node: Node<'_>) {
        // SAFETY: C borrows this initialized node synchronously.
        unsafe {
            written(node.as_raw(), 1);
            callback(self.ast.native, node.as_raw());
        }
    }
}

type DispatchNode = unsafe extern "C" fn(*mut c_void, RawNode);
type ConfiguredOwner = unsafe extern "C" fn(*mut c_void, RawNode) -> bool;

#[repr(C)]
struct Dispatch {
    native: *mut c_void,
    configured_owner: Option<ConfiguredOwner>,
    function: DispatchNode,
    statement: DispatchNode,
    initializer: unsafe extern "C" fn(*mut c_void, RawNode, Name) -> bool,
    field_reference: DispatchNode,
    callable_arguments: DispatchNode,
    call_target: DispatchNode,
    synthetic_view: unsafe extern "C" fn(*mut c_void) -> Context,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_dispatch_call_node(
    dispatch: &Dispatch,
    node: RawNode,
) {
    if node.is_null() {
        return;
    }
    // SAFETY: C keeps the source tree and callback context live for this walk.
    unsafe {
        let kind = node.kind();
        let native = dispatch.native;
        if let Some(owner) = dispatch.configured_owner {
            if owner(native, node) {
                return;
            }
            // Native functions nested in configured bodies still own their calls.
            if kind == c"function_definition" {
                (dispatch.function)(native, node);
                return;
            }
        }

        (dispatch.statement)(native, node);
        if (dispatch.initializer)(native, node, c_str(kind)) {
            return;
        }
        let synthetic = (dispatch.synthetic_view)(native);
        if kind == c"field_expression" {
            (dispatch.field_reference)(native, node);
        }
        if kind == c"call_expression" {
            (dispatch.callable_arguments)(native, node);
            (dispatch.call_target)(native, node);
        } else {
            cbm_rust_c_resolve_synthetic_calls(&synthetic, node, c_str(kind));
        }
        cbm_rust_c_walk_call_children(&synthetic, node, c_str(kind));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_resolve_synthetic_calls(
    ctx: &Context,
    node: RawNode,
    kind: Name,
) {
    // SAFETY: C lends an active node and its NUL-terminated kind.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let kind = CStr::from_ptr(kind).to_bytes();
        if kind == b"new_expression" {
            ctx.new_call(node);
        } else if ctx.cpp {
            match kind {
                b"declaration" => ctx.declaration(node),
                b"delete_expression" => ctx.delete_call(node),
                b"binary_expression" => ctx.binary_call(node, false),
                b"assignment_expression" => ctx.binary_call(node, true),
                b"field_expression" => ctx.indexed_operator(node, true),
                b"subscript_expression" => ctx.indexed_operator(node, false),
                b"unary_expression"
                | b"pointer_expression"
                | b"update_expression" => {
                    ctx.unary_call(node, kind == b"update_expression")
                }
                b"if_statement" | b"while_statement" | b"do_statement" => {
                    ctx.conversion(node)
                }
                _ => {}
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_walk_call_children(
    ctx: &Context,
    node: RawNode,
    kind: Name,
) {
    // SAFETY: C lends the active node and current mutable scope state.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let kind = CStr::from_ptr(kind).to_bytes();
        let control = matches!(
            kind,
            b"if_statement"
                | b"for_statement"
                | b"for_range_loop"
                | b"while_statement"
                | b"do_statement"
                | b"switch_statement"
                | b"catch_clause"
        );
        let scoped = control
            || matches!(kind, b"compound_statement" | b"lambda_expression");
        let count = ctx.fp_count.read();
        if scoped {
            let new_scope = (ctx.push_scope)(ctx.ast.arena, ctx.scope.read());
            write(ctx.scope, new_scope);
        }
        if control {
            write(ctx.control_depth, ctx.control_depth.read() + 1);
        }
        if kind == b"catch_clause"
            && let Some(parameters) = node.field(c"parameters")
        {
            for param in named(parameters) {
                ctx.visit(ctx.statement, param);
            }
        }
        if kind == b"lambda_expression" {
            ctx.capture(node);
        }
        for child in node.children() {
            ctx.visit(ctx.walk, child);
        }
        if scoped {
            let parent = (ctx.pop_scope)(ctx.scope.read());
            write(ctx.scope, parent);
            write(ctx.fp_count, count);
        }
        if control {
            write(ctx.control_depth, ctx.control_depth.read() - 1);
        }
    }
}
