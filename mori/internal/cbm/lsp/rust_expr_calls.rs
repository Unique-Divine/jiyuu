//! Infer types for Rust symbols, member accesses, and invocations.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, cbm_arena_sprintf, cbm_registry_lookup_func,
    cbm_registry_lookup_symbol, cbm_registry_lookup_type,
};
use crate::node_helpers::{cbm_arena_strndup, cbm_node_text};
use crate::rust_dispatch::{
    cbm_rust_derefs_to_first_arg, cbm_rust_local_impl_method,
    cbm_rust_lookup_field, cbm_rust_lookup_method,
};
use crate::rust_imports::cbm_rust_resolve_use;
use crate::rust_path::{cbm_rust_path_normalize, cbm_rust_path_strip_turbofish};
use crate::rust_statement::{
    NAMED, REFERENCE, StatementView, TEMPLATE, TypeView,
    cbm_rust_statement_resolve_path, cbm_rust_statement_view,
    cbm_rust_type_view,
};
use crate::rust_substitute::cbm_rust_substitute_type;
use crate::rust_template_methods;
use crate::ts_member_lookup::cbm_registry_lookup_method_aliased;
use crate::ts_type_text::ffi::cbm_type_template;

type Name = *const c_char;
type Eval = unsafe extern "C" fn(*mut c_void, &RawNode) -> Type;

const POINTER: u32 = 2;
const SLICE: u32 = 3;
const FUNCTION: u32 = 6;
const BUILTIN: u32 = 9;
const TUPLE: u32 = 10;

#[repr(C)]
pub(super) struct Function {
    signature: Type,
    pub(super) receiver: Name,
    pub(super) short_name: Name,
    type_params: *const Name,
    pub(super) qualified: Name,
    pub(super) flags: u32,
}

unsafe extern "C" {
    pub(super) fn cbm_rust_expr_function(row: *const RegisteredFunc)
    -> Function;
}

/// # Safety
/// The type is borrowed from the current context or registry.
unsafe fn returns(ty: Type) -> Option<Type> {
    // SAFETY: The native view gives access to the first return slot.
    unsafe {
        let view = cbm_rust_type_view(ty);
        if view.kind != FUNCTION || view.children.is_null() {
            return None;
        }
        let first = *view.children;
        (!first.is_null()).then_some(first)
    }
}

/// # Safety
/// The type is borrowed from the current context or registry.
pub(super) unsafe fn is_self(ty: Type) -> bool {
    // SAFETY: The type view lends the initialized name of a named type.
    unsafe {
        let view = cbm_rust_type_view(ty);
        view.kind == NAMED
            && !view.name.is_null()
            && CStr::from_ptr(view.name) == c"Self"
    }
}

/// # Safety
/// Each reference link belongs to the current context.
pub(super) unsafe fn dereference(
    mut ty: Type,
    through_pointers: bool,
) -> (Type, TypeView) {
    // SAFETY: Each inner type is borrowed from its arena or registry.
    unsafe {
        let mut view = cbm_rust_type_view(ty);
        while view.kind == REFERENCE
            || (through_pointers && view.kind == POINTER)
        {
            ty = view.inner;
            view = cbm_rust_type_view(ty);
        }
        (ty, view)
    }
}

struct Evaluator {
    ctx: *mut c_void,
    view: StatementView,
    fallback: Eval,
}

impl Evaluator {
    /// # Safety
    /// The source and node must belong to the same live file.
    unsafe fn text(&self, node: Node<'_>) -> *mut c_char {
        // SAFETY: The native arena and source remain live for the copy.
        unsafe {
            cbm_node_text(
                self.view.arena.cast(),
                *node.as_raw(),
                self.view.source,
            )
        }
    }

    /// # Safety
    /// The callback lends this node to a live resolver context.
    unsafe fn visit(&self, eval: Eval, node: Node<'_>) -> Type {
        let raw = node.as_raw();
        // SAFETY: The callback borrows only this initialized node.
        unsafe {
            ffi_output::written(raw, 1);
            eval(self.ctx, raw)
        }
    }

    /// # Safety
    /// Names and registry rows must stay live in the current context.
    unsafe fn registered(&self, qn: Name) -> Option<Type> {
        // SAFETY: Both lookups borrow the existing registry and names.
        unsafe {
            let function = cbm_rust_expr_function(cbm_registry_lookup_func(
                self.view.registry,
                qn,
            ));
            if !function.signature.is_null() {
                return Some(function.signature);
            }
            (!cbm_registry_lookup_type(self.view.registry, qn).is_null())
                .then(|| cbm_type_named(self.view.arena.cast(), qn))
        }
    }

    /// # Safety
    /// The scope, native registry, and identifier belong to the current file.
    unsafe fn identifier(&self, name: Name) -> Type {
        // SAFETY: The name and the queried scope and registry stay live.
        unsafe {
            if name.is_null() {
                return cbm_type_unknown();
            }
            let ty = cbm_scope_lookup(self.view.scope.cast(), name);
            if !cbm_type_is_unknown(ty) {
                return ty;
            }
            let function = cbm_rust_expr_function(cbm_registry_lookup_symbol(
                self.view.registry,
                self.view.module,
                name,
            ));
            if !function.signature.is_null() {
                return function.signature;
            }
            let alias = cbm_rust_resolve_use(self.ctx, name);
            if !alias.is_null() {
                let qn = cbm_rust_path_normalize(self.view.arena.cast(), alias);
                if let Some(ty) = self.registered(qn) {
                    return ty;
                }
            }
            let local = self.qualify(name);
            if !cbm_registry_lookup_type(self.view.registry, local).is_null() {
                return cbm_type_named(self.view.arena.cast(), local);
            }
            cbm_type_unknown()
        }
    }

    /// # Safety
    /// The arena and name must remain live through the format call.
    unsafe fn qualify(&self, name: Name) -> Name {
        // SAFETY: The C formatter copies the two input strings immediately.
        unsafe {
            cbm_arena_sprintf(
                self.view.arena,
                ffi_output::c_str(c"%s.%s"),
                self.view.module,
                name,
            )
        }
    }

    /// # Safety
    /// The receiver and arguments borrow this context's registry and tree.
    unsafe fn constructed(
        &self,
        receiver: Name,
        short_name: &[u8],
        args: Option<Node<'_>>,
    ) -> Type {
        // SAFETY: Recursion and the constructors borrow data from the same context.
        unsafe {
            if short_name == b"new"
                && cbm_rust_derefs_to_first_arg(receiver)
                && let Some(arg) =
                    args.and_then(|list| list.named_children().next())
            {
                let element = self.expr(arg);
                if !element.is_null() && !cbm_type_is_unknown(element) {
                    ffi_output::written(&element, 1);
                    return cbm_type_template(
                        self.view.arena.cast(),
                        receiver,
                        &element,
                        1,
                    );
                }
            }
            cbm_type_named(self.view.arena.cast(), receiver)
        }
    }

    /// # Safety
    /// The registry, qualified path, and arguments belong to the live file.
    unsafe fn direct_call(
        &self,
        qn: Name,
        args: Option<Node<'_>>,
    ) -> Option<Type> {
        // SAFETY: Each native query borrows the current registry and path.
        unsafe {
            if qn.is_null() {
                return None;
            }
            if !cbm_registry_lookup_type(self.view.registry, qn).is_null() {
                return Some(cbm_type_named(self.view.arena.cast(), qn));
            }
            let function = cbm_rust_expr_function(cbm_registry_lookup_func(
                self.view.registry,
                qn,
            ));
            if let Some(ret) = returns(function.signature) {
                if !function.receiver.is_null() {
                    if cbm_type_is_unknown(ret) && !function.short_name.is_null()
                    {
                        let short_name =
                            CStr::from_ptr(function.short_name).to_bytes();
                        if matches!(
                            short_name,
                            b"new"
                                | b"default"
                                | b"open"
                                | b"create"
                                | b"create_new"
                                | b"bind"
                                | b"connect"
                                | b"spawn"
                                | b"now"
                                | b"from"
                        ) || short_name.starts_with(b"from_")
                            || short_name.starts_with(b"with_")
                        {
                            return Some(self.constructed(
                                function.receiver,
                                short_name,
                                args,
                            ));
                        }
                    }
                    if is_self(ret) {
                        return Some(cbm_type_named(
                            self.view.arena.cast(),
                            function.receiver,
                        ));
                    }
                }
                return Some(ret);
            }

            let bytes = CStr::from_ptr(qn).to_bytes();
            let dot = bytes.iter().rposition(|&byte| byte == b'.')?;
            let mut head: Name =
                cbm_arena_strndup(self.view.arena.cast(), qn, dot);
            let short_name = qn.add(dot + 1);
            let mut member = cbm_registry_lookup_method_aliased(
                self.view.registry,
                head,
                short_name,
            );
            if member.is_null() && !self.view.module.is_null() {
                let full = self.qualify(head);
                member = cbm_registry_lookup_method_aliased(
                    self.view.registry,
                    full,
                    short_name,
                );
                if !member.is_null() {
                    head = full;
                }
            }
            let ret = returns(cbm_rust_expr_function(member).signature)?;
            if is_self(ret) {
                return Some(cbm_type_named(self.view.arena.cast(), head));
            }
            let short_name = CStr::from_ptr(short_name).to_bytes();
            if cbm_type_is_unknown(ret)
                && matches!(
                    short_name,
                    b"new" | b"default" | b"with_capacity" | b"from"
                )
            {
                return Some(self.constructed(head, short_name, args));
            }
            Some(ret)
        }
    }

    /// # Safety
    /// The receiver type and member name belong to the current resolver.
    unsafe fn member(&self, recv: Type, member: Name) -> Type {
        // SAFETY: The receiver and registry rows are live throughout the lookup.
        unsafe {
            if recv.is_null() || member.is_null() {
                return cbm_type_unknown();
            }
            let (_, view) = dereference(recv, true);
            let owner = match view.kind {
                NAMED | TEMPLATE => view.name,
                SLICE => ffi_output::c_str(c"core.slice"),
                BUILTIN if !view.name.is_null() => {
                    match CStr::from_ptr(view.name).to_bytes() {
                        b"str" => ffi_output::c_str(c"core.str"),
                        b"String" => ffi_output::c_str(c"alloc.string.String"),
                        _ => view.name,
                    }
                }
                _ => return cbm_type_unknown(),
            };
            if owner.is_null() {
                return cbm_type_unknown();
            }
            let mut method =
                cbm_rust_lookup_method(self.view.registry, owner, member);
            if method.is_null() {
                method = cbm_rust_local_impl_method(
                    self.ctx,
                    self.view.arena,
                    self.view.registry,
                    self.view.module,
                    owner,
                    member,
                );
            }
            let method = cbm_rust_expr_function(method);
            if !method.signature.is_null() {
                if view.kind == TEMPLATE
                    && !view.children.is_null()
                    && !method.type_params.is_null()
                {
                    return cbm_rust_substitute_type(
                        self.view.arena.cast(),
                        method.signature,
                        method.type_params,
                        view.children,
                    );
                }
                if returns(method.signature).is_some_and(|ty| is_self(ty)) {
                    return cbm_type_named(self.view.arena.cast(), owner);
                }
                return method.signature;
            }
            let field =
                cbm_rust_lookup_field(self.view.registry, owner, member, 0);
            if field.is_null() {
                cbm_type_unknown()
            } else {
                field
            }
        }
    }

    /// # Safety
    /// The field expression and its receiver belong to the current file.
    unsafe fn field(&self, node: Node<'_>) -> Type {
        // SAFETY: Both children stay live through the value inference.
        unsafe {
            let (Some(value), Some(field)) =
                (node.field(c"value"), node.field(c"field"))
            else {
                return cbm_type_unknown();
            };
            let recv = self.expr(value);
            if field.kind() != c"integer_literal" {
                return self.member(recv, self.text(field));
            }
            let (_, tuple) = dereference(recv, false);
            if tuple.kind == TUPLE {
                let text = self.text(field);
                if !text.is_null() {
                    let index: c_int = libc::atoi(text);
                    if (0..tuple.count).contains(&index) {
                        return *tuple.children.add(index as usize);
                    }
                }
            }
            cbm_type_unknown()
        }
    }

    /// # Safety
    /// The function expression and arguments borrow the current source.
    unsafe fn call(&self, node: Node<'_>) -> Type {
        // SAFETY: All operations borrow the current source, registry and arena.
        unsafe {
            let Some(function) = node.field(c"function") else {
                return cbm_type_unknown();
            };
            match function.kind().to_bytes() {
                b"identifier" | b"scoped_identifier" => {
                    let path = self.text(function);
                    if !path.is_null() {
                        cbm_rust_path_strip_turbofish(path);
                        let qn = cbm_rust_statement_resolve_path(self.ctx, path);
                        if let Some(ty) =
                            self.direct_call(qn, node.field(c"arguments"))
                        {
                            return ty;
                        }
                    }
                }
                b"field_expression" => {
                    if let (Some(value), Some(field)) =
                        (function.field(c"value"), function.field(c"field"))
                    {
                        let recv = self.expr(value);
                        let method = self.text(field);
                        if !recv.is_null() && !method.is_null() {
                            let (base, view) = dereference(recv, false);
                            if let Some(ty) = rust_template_methods::infer(
                                self.view.arena.cast(),
                                base,
                                method,
                            ) {
                                return ty;
                            }
                            let member = self.member(recv, method);
                            if let Some(ret) = returns(member) {
                                if is_self(ret) && view.kind == NAMED {
                                    return cbm_type_named(
                                        self.view.arena.cast(),
                                        view.name,
                                    );
                                }
                                return ret;
                            }
                            return member;
                        }
                    }
                }
                _ => {}
            }
            let ty = self.expr(function);
            returns(ty).unwrap_or_else(|| {
                if cbm_rust_type_view(ty).kind == NAMED {
                    ty
                } else {
                    cbm_type_unknown()
                }
            })
        }
    }

    /// # Safety
    /// The node and context must borrow the source file throughout inference.
    unsafe fn expr(&self, node: Node<'_>) -> Type {
        // SAFETY: Each branch evaluates or borrows nodes in this same file.
        unsafe {
            match node.kind().to_bytes() {
                b"identifier" => self.identifier(self.text(node)),
                b"self" | b"self_parameter" => cbm_scope_lookup(
                    self.view.scope.cast(),
                    ffi_output::c_str(c"self"),
                ),
                b"scoped_identifier" => {
                    let path = self.text(node);
                    if path.is_null() {
                        return cbm_type_unknown();
                    }
                    let qn = cbm_rust_statement_resolve_path(self.ctx, path);
                    self.registered(qn).unwrap_or_else(|| cbm_type_unknown())
                }
                b"generic_function" => {
                    if let Some(function) = node.field(c"function") {
                        self.expr(function)
                    } else {
                        self.visit(self.fallback, node)
                    }
                }
                b"field_expression" => self.field(node),
                b"call_expression" => self.call(node),
                _ => self.visit(self.fallback, node),
            }
        }
    }
}

/// # Safety
/// The C context, fallback, and optional node must share live source data.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_eval_expr_type(
    ctx: *mut c_void,
    node: &RawNode,
    fallback: Eval,
) -> Type {
    // SAFETY: The native call lends a live context and source tree.
    unsafe {
        if node.is_null() {
            return cbm_type_unknown();
        }
        Evaluator {
            ctx,
            view: cbm_rust_statement_view(ctx),
            fallback,
        }
        .expr(Node::from_root(node))
    }
}
