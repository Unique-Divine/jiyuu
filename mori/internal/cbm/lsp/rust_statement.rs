//! Bind names and callable identities from Rust statements and patterns.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{
    TYPE_BUILTIN, TYPE_FUNC, TYPE_PARAM, TYPE_POINTER, TYPE_SLICE, Type,
    cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::java_statement::{Scope, cbm_scope_bind};
use crate::native_scope::{cbm_scope_contains, cbm_scope_lookup_callable};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_sprintf,
    cbm_registry_lookup_func,
};
use crate::node_helpers::cbm_node_text;
use crate::rust_dispatch::cbm_rust_lookup_field;

type Name = *const c_char;

pub(super) const NAMED: c_uint = 1;
const TUPLE: c_uint = 10;
pub(super) const REFERENCE: c_uint = 12;
pub(super) const TEMPLATE: c_uint = 14;

#[repr(C)]
pub(super) struct StatementView {
    pub(super) arena: *mut Arena,
    pub(super) source: Name,
    pub(super) module: Name,
    pub(super) scope: Scope,
    pub(super) registry: *const TypeRegistry,
    unconditional: bool,
}

#[repr(C)]
pub(super) struct TypeView {
    pub(super) name: Name,
    pub(super) inner: Type,
    pub(super) children: *const Type,
    pub(super) count: c_int,
    pub(super) kind: c_uint,
}

/// The type and its children must stay live while this view is borrowed.
pub(super) unsafe fn cbm_rust_type_view(ty: Type) -> TypeView {
    let mut view = TypeView {
        name: null(),
        inner: null(),
        children: null(),
        count: 0,
        kind: 0,
    };
    // SAFETY: A live native type's discriminator identifies its active payload.
    unsafe {
        let Some(ty) = ty.as_ref() else {
            return view;
        };
        view.kind = ty.kind;
        match ty.kind {
            NAMED | TYPE_BUILTIN | TYPE_PARAM => view.name = ty.data.name,
            TYPE_POINTER | TYPE_SLICE | REFERENCE => {
                view.inner = ty.data.element
            }
            TYPE_FUNC => view.children = ty.data.signature.returns,
            TUPLE => {
                let tuple = ty.data.tuple;
                view.children = tuple.elems;
                view.count = tuple.count;
            }
            TEMPLATE => {
                let template = ty.data.template;
                view.name = template.name;
                view.children = template.args;
                view.count = template.count;
            }
            _ => {}
        }
    }
    view
}

unsafe extern "C" {
    fn cbm_scope_bind_callable(
        scope: Scope,
        name: Name,
        ty: Type,
        callable: Name,
    );
    fn cbm_scope_update_callable(
        scope: Scope,
        name: Name,
        callable: Name,
    ) -> bool;
    pub(super) fn cbm_rust_statement_view(ctx: *mut c_void) -> StatementView;
    pub(super) fn cbm_rust_statement_parse_type(
        ctx: *mut c_void,
        node: &RawNode,
    ) -> Type;
    fn cbm_rust_statement_eval(
        ctx: *mut c_void,
        node: &RawNode,
        expected: Type,
    ) -> Type;
    pub(super) fn cbm_rust_statement_resolve_path(
        ctx: *mut c_void,
        path: Name,
    ) -> Name;
    fn cbm_rust_statement_resolve_callable(
        ctx: *mut c_void,
        node: &RawNode,
    ) -> Name;
    pub(super) fn cbm_rust_statement_function_qn(
        row: *const RegisteredFunc,
    ) -> Name;
}

struct Walker {
    ctx: *mut c_void,
    view: StatementView,
}

fn ffi_node<'a>(node: &'a Node<'_>) -> &'a RawNode {
    let raw = node.as_raw();
    // SAFETY: The node holds its initialized native context and tree pointers.
    unsafe { ffi_output::written(raw, 1) };
    raw
}

impl Walker {
    /// # Safety
    /// The context's tree, source and arena must remain live.
    unsafe fn text(&self, node: Option<Node<'_>>) -> Name {
        let node = node.map_or(RawNode::NULL, |node| *node.as_raw());
        // SAFETY: The caller lends the live source, arena, and matching node.
        unsafe { cbm_node_text(self.view.arena.cast(), node, self.view.source) }
    }

    /// # Safety
    /// The native type and elements belong to the live arena or registry.
    unsafe fn base(ty: Type) -> TypeView {
        // SAFETY: A native reference row lends its inner type to the walker.
        unsafe {
            let mut view = cbm_rust_type_view(ty);
            while view.kind == REFERENCE {
                view = cbm_rust_type_view(view.inner);
            }
            view
        }
    }

    /// # Safety
    /// The caller lends the current tree, context, and all type rows.
    unsafe fn bind_pattern(&self, pattern: Node<'_>, ty: Type) {
        // SAFETY: Nodes, types, names, and scope are borrowed for the entire walk.
        unsafe {
            match pattern.kind().to_bytes() {
                b"identifier" => {
                    let name = self.text(Some(pattern));
                    if !name.is_null() && CStr::from_ptr(name) != c"_" {
                        cbm_scope_bind(self.view.scope, name, ty);
                    }
                }
                b"captured_pattern" => {
                    if let Some(name_node) = pattern.field(c"name") {
                        let name = self.text(Some(name_node));
                        if !name.is_null() && CStr::from_ptr(name) != c"_" {
                            cbm_scope_bind(self.view.scope, name, ty);
                        }
                    }
                    if let Some(inner) = pattern.field(c"pattern") {
                        self.bind_pattern(inner, ty);
                    }
                }
                b"ref_pattern" | b"mut_pattern" | b"reference_pattern"
                | b"or_pattern" => {
                    if let Some(inner) = pattern.named_children().next() {
                        self.bind_pattern(inner, ty);
                    }
                }
                b"tuple_pattern" => {
                    let base = Self::base(ty);
                    for (index, inner) in pattern.named_children().enumerate() {
                        let part = if base.kind == TUPLE
                            && index < base.count.max(0) as usize
                            && !base.children.is_null()
                        {
                            *base.children.add(index)
                        } else {
                            cbm_type_unknown()
                        };
                        self.bind_pattern(inner, part);
                    }
                }
                b"tuple_struct_pattern" => {
                    let base = Self::base(ty);
                    let part = if base.kind == TEMPLATE
                        && base.count > 0
                        && !base.children.is_null()
                    {
                        *base.children
                    } else {
                        cbm_type_unknown()
                    };
                    for inner in pattern.named_children().skip(1) {
                        self.bind_pattern(inner, part);
                    }
                }
                b"struct_pattern" => {
                    let base = Self::base(ty);
                    let receiver = if matches!(base.kind, NAMED | TEMPLATE) {
                        base.name
                    } else {
                        null()
                    };
                    for field in pattern
                        .field(c"body")
                        .unwrap_or(pattern)
                        .named_children()
                    {
                        let (name, subpattern) = match field.kind().to_bytes() {
                            b"field_pattern" => (
                                self.text(field.field(c"name")),
                                field.field(c"pattern"),
                            ),
                            b"shorthand_field_identifier" | b"identifier" => {
                                let name = self.text(Some(field));
                                if name.is_null() || CStr::from_ptr(name) == c"_"
                                {
                                    continue;
                                }
                                (name, None)
                            }
                            _ => continue,
                        };
                        if name.is_null() {
                            continue;
                        }
                        let ty = if receiver.is_null() {
                            cbm_type_unknown()
                        } else {
                            cbm_rust_lookup_field(
                                self.view.registry,
                                receiver,
                                name,
                                0,
                            )
                        };
                        let ty =
                            if ty.is_null() { cbm_type_unknown() } else { ty };
                        if let Some(subpattern) = subpattern {
                            self.bind_pattern(subpattern, ty);
                        } else {
                            cbm_scope_bind(self.view.scope, name, ty);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// # Safety
    /// The node and context belong to the live tree and registry.
    unsafe fn initializer_callable(&self, node: Node<'_>) -> Name {
        let kind = node.kind().to_bytes();
        if !matches!(kind, b"identifier" | b"scoped_identifier") {
            return null();
        }
        // SAFETY: The current scope and registered names stay live through lookup.
        unsafe {
            let path = self.text(Some(node));
            if path.is_null() {
                return null();
            }
            if kind == b"identifier"
                && cbm_scope_contains(self.view.scope.cast(), path)
            {
                return cbm_scope_lookup_callable(self.view.scope.cast(), path);
            }
            let resolved = cbm_rust_statement_resolve_path(self.ctx, path);
            if resolved.is_null() {
                return null();
            }
            let mut func =
                cbm_registry_lookup_func(self.view.registry, resolved);
            if func.is_null()
                && kind == b"identifier"
                && !self.view.module.is_null()
            {
                let qualified = cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    self.view.module,
                    resolved,
                );
                func = cbm_registry_lookup_func(self.view.registry, qualified);
            }
            if func.is_null() {
                null()
            } else {
                cbm_rust_statement_function_qn(func)
            }
        }
    }

    /// # Safety
    /// The statement and context belong to the same live tree.
    unsafe fn statement(&self, node: Node<'_>) {
        let kind = node.kind().to_bytes();
        // SAFETY: Type, scope, and AST operations all borrow from this live context.
        unsafe {
            match kind {
                b"let_declaration" => {
                    let pattern = node.field(c"pattern");
                    let value = node.field(c"value");
                    let annotated = node.field(c"type").map_or(null(), |ty| {
                        cbm_rust_statement_parse_type(self.ctx, ffi_node(&ty))
                    });
                    let mut ty = annotated;
                    if (ty.is_null() || cbm_type_is_unknown(ty))
                        && let Some(value) = value
                    {
                        ty = cbm_rust_statement_eval(
                            self.ctx,
                            ffi_node(&value),
                            annotated,
                        );
                    }
                    if ty.is_null() {
                        ty = cbm_type_unknown();
                    }
                    if let Some(pattern) = pattern {
                        self.bind_pattern(pattern, ty);
                        if pattern.kind() == c"identifier"
                            && let Some(value) = value
                        {
                            let name = self.text(Some(pattern));
                            let target = self.initializer_callable(value);
                            if !name.is_null() && !target.is_null() {
                                cbm_scope_bind_callable(
                                    self.view.scope,
                                    name,
                                    ty,
                                    target,
                                );
                            }
                        }
                    }
                }
                b"assignment_expression" | b"compound_assignment_expr" => {
                    if let Some(left) = node
                        .field(c"left")
                        .filter(|left| left.kind() == c"identifier")
                    {
                        let name = self.text(Some(left));
                        if !name.is_null()
                            && cbm_scope_contains(self.view.scope.cast(), name)
                        {
                            let target = if kind == b"assignment_expression"
                                && self.view.unconditional
                                && let Some(right) = node.field(c"right")
                            {
                                cbm_rust_statement_resolve_callable(
                                    self.ctx,
                                    ffi_node(&right),
                                )
                            } else {
                                null()
                            };
                            cbm_scope_update_callable(
                                self.view.scope,
                                name,
                                target,
                            );
                        }
                    }
                }
                b"const_item" | b"static_item" => {
                    let ty = node.field(c"type").map_or_else(
                        || cbm_type_unknown(),
                        |ty| {
                            cbm_rust_statement_parse_type(
                                self.ctx,
                                ffi_node(&ty),
                            )
                        },
                    );
                    if let Some(name_node) = node.field(c"name") {
                        let name = self.text(Some(name_node));
                        if !name.is_null() {
                            cbm_scope_bind(self.view.scope, name, ty);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// # Safety
/// The context, source tree, and type stay live through binding.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_bind_pattern(
    ctx: *mut c_void,
    pattern: &RawNode,
    ty: Type,
) {
    if pattern.is_null() {
        return;
    }
    // SAFETY: The caller lends the live context and tree for the binding walk.
    unsafe {
        let view = cbm_rust_statement_view(ctx);
        Walker { ctx, view }.bind_pattern(Node::from_root(pattern), ty);
    }
}

/// # Safety
/// The context and source tree must remain live through the statement.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_process_statement(
    ctx: *mut c_void,
    node: &RawNode,
) {
    if node.is_null() {
        return;
    }
    // SAFETY: The caller lends the live context and tree for the statement walk.
    unsafe {
        let view = cbm_rust_statement_view(ctx);
        Walker { ctx, view }.statement(Node::from_root(node));
    }
}
