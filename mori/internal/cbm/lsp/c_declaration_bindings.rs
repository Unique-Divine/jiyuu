//! C-family variable declarations, decompositions, and pointer reassignment.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::null;

use crate::c_member_lookup::type_name;
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    TYPE_FUNC, TYPE_POINTER, TYPE_SLICE, TYPE_TEMPLATE, Type, cbm_type_slice,
    cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::Scope;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    RegisteredType, cbm_arena_sprintf, cbm_registry_lookup_type,
};
use crate::rust_rustdoc::cbm_type_reference;

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;

#[repr(C)]
pub(crate) struct Context {
    pub(crate) ast: Ast,
    pub(crate) scope: *mut Scope,
    control_depth: c_int,
    parse_decl: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
    field_at: unsafe extern "C" fn(*const RegisteredType, c_int) -> Type,
    pub(crate) bind: unsafe extern "C" fn(*mut Scope, Name, Type),
    exact: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Name,
    dynamic:
        unsafe extern "C" fn(*mut c_void, *const RawNode, *mut bool) -> Name,
    pointer_add: unsafe extern "C" fn(*mut c_void, Name, Name),
    pointer_find: unsafe extern "C" fn(*mut c_void, Name) -> c_int,
    pointer_update: unsafe extern "C" fn(*mut c_void, Name, Name),
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
}

fn last_named(node: Node<'_>) -> Option<Node<'_>> {
    node.named_child_count()
        .checked_sub(1)
        .and_then(|last| node.named_child(last))
}

pub(crate) fn pointer_end(
    mut node: Option<Node<'_>>,
) -> (Option<Node<'_>>, usize) {
    let mut count = 0;
    while let Some(child) =
        node.filter(|child| child.kind() == c"pointer_declarator")
    {
        count += 1;
        node = last_named(child);
    }
    (node.filter(|child| child.kind() == c"identifier"), count)
}

impl Context {
    pub(crate) unsafe fn name(&self, node: Option<Node<'_>>) -> Name {
        // SAFETY: The name node borrows the live tree and C copies its text.
        unsafe {
            node.filter(|node| node.kind() == c"identifier")
                .map_or(null(), |node| self.ast.text(node))
        }
    }

    unsafe fn exact_target(&self, value: Option<Node<'_>>) -> Name {
        // SAFETY: The node borrows the live tree through the native lookup.
        unsafe {
            let Some(value) = value else { return null() };
            written(value.as_raw(), 1);
            (self.exact)(self.ast.native, value.as_raw())
        }
    }

    unsafe fn structured(&self, node: Node<'_>, value: Option<Node<'_>>) {
        // SAFETY: The template, fields, and bindings borrow live arena storage.
        unsafe {
            let source = if value.is_some() {
                c_simplify_type(self.ast.native, self.ast.eval(value), false)
            } else {
                cbm_type_unknown()
            };
            self.decompose(node, source);
        }
    }

    pub(crate) unsafe fn decompose(&self, node: Node<'_>, source: Type) {
        // SAFETY: The parser and type registry own the values while binding names.
        unsafe {
            let mut index = 0;
            for child in named(node) {
                let name = self.name(Some(child));
                if name.is_null() {
                    continue;
                }
                let mut ty = cbm_type_unknown();
                if let Some(source) = source.as_ref() {
                    if source.kind == TYPE_TEMPLATE {
                        let template = source.data.template;
                        if index < template.count && !template.args.is_null() {
                            ty = *template.args.add(index as usize);
                        }
                    }
                    if cbm_type_is_unknown(ty) && source.kind == TYPE_SLICE {
                        ty = source.data.element;
                    }
                    if cbm_type_is_unknown(ty) {
                        let qualified = type_name(source);
                        let mut row = if qualified.is_null() {
                            null()
                        } else {
                            cbm_registry_lookup_type(
                                self.ast.registry,
                                qualified,
                            )
                        };
                        if row.is_null()
                            && !qualified.is_null()
                            && !self.ast.module.is_null()
                        {
                            let name = cbm_arena_sprintf(
                                self.ast.arena,
                                c_str(c"%s.%s"),
                                self.ast.module,
                                qualified,
                            );
                            row = cbm_registry_lookup_type(
                                self.ast.registry,
                                name,
                            );
                        }
                        let field = (self.field_at)(row, index);
                        if !field.is_null() {
                            ty = field;
                        }
                    }
                }
                (self.bind)(self.scope, name, ty);
                index += 1;
            }
        }
    }

    unsafe fn initialized(&self, node: Node<'_>, base: Type, infer: bool) {
        // SAFETY: The AST and all callback data belong to the live resolver.
        unsafe {
            let declaration = node.field(c"declarator");
            let value = node.field(c"value");
            let mut ty = if infer && value.is_some() {
                self.ast.eval(value)
            } else {
                base
            };
            let Some(decl) = declaration else { return };
            let name = match decl.kind().to_bytes() {
                b"identifier" => self.ast.text(decl),
                b"pointer_declarator" => {
                    let (child, count) = pointer_end(Some(decl));
                    let name = self.name(child);
                    if !infer {
                        for _ in 0..count {
                            ty = self.ast.pointer(ty);
                        }
                    }
                    name
                }
                b"reference_declarator" => {
                    let child = decl.named_child(0);
                    if let Some(binding) = child.filter(|child| {
                        child.kind() == c"structured_binding_declarator"
                    }) {
                        self.structured(binding, value);
                        return;
                    }
                    let name = self.name(child);
                    if !infer {
                        ty = cbm_type_reference(self.ast.arena.cast(), ty);
                    }
                    name
                }
                b"function_declarator" => {
                    let mut inner = decl.field(c"declarator");
                    while let Some(node) = inner.filter(|node| {
                        matches!(
                            node.kind().to_bytes(),
                            b"parenthesized_declarator" | b"pointer_declarator"
                        )
                    }) {
                        inner = last_named(node);
                    }
                    let name = self.name(inner);
                    ty = self.ast.pointer(ty);
                    name
                }
                b"array_declarator" => {
                    let name = self.name(decl.field(c"declarator"));
                    ty = cbm_type_slice(self.ast.arena.cast(), ty);
                    name
                }
                b"structured_binding_declarator" => {
                    self.structured(decl, value);
                    return;
                }
                _ => null(),
            };
            if name.is_null()
                || *name == 0
                || libc::strcmp(name, c_str(c"_")) == 0
            {
                return;
            }
            (self.bind)(self.scope, name, ty);

            let callable = ty
                .as_ref()
                .is_some_and(|ty| matches!(ty.kind, TYPE_FUNC | TYPE_POINTER));
            let mut target = self.exact_target(value);
            if target.is_null()
                && let Some(value) = value
            {
                let mut cast = false;
                written(value.as_raw(), 1);
                written(&cast, 1);
                let dll =
                    (self.dynamic)(self.ast.native, value.as_raw(), &mut cast);
                if !dll.is_null() && (callable || cast) {
                    target = cbm_arena_sprintf(
                        self.ast.arena,
                        c_str(c"external.%s"),
                        dll,
                    );
                }
            }
            if callable || !target.is_null() {
                (self.pointer_add)(self.ast.native, name, target);
            }
        }
    }

    unsafe fn bare_function_pointer(&self, decl: Node<'_>, base: Type) {
        // SAFETY: The parser node and scope belong to the live resolver.
        unsafe {
            let mut inner = decl.field(c"declarator");
            let mut pointer = false;
            while let Some(node) = inner {
                match node.kind().to_bytes() {
                    b"pointer_declarator" => pointer = true,
                    b"parenthesized_declarator" | b"reference_declarator" => {}
                    b"identifier" if pointer => {
                        let name = self.ast.text(node);
                        if !name.is_null() && *name != 0 {
                            (self.bind)(
                                self.scope,
                                name,
                                self.ast.pointer(base),
                            );
                            (self.pointer_add)(self.ast.native, name, null());
                        }
                        break;
                    }
                    _ => break,
                }
                inner = last_named(node);
            }
        }
    }

    unsafe fn declaration(&self, node: Node<'_>) {
        // SAFETY: C owns the scope and type arena. All children borrow the same tree.
        unsafe {
            written(node.as_raw(), 1);
            let mut base = (self.parse_decl)(self.ast.native, node.as_raw());
            let mut infer = false;
            for child in named(node) {
                match child.kind().to_bytes() {
                    b"placeholder_type_specifier" | b"auto" => {
                        infer = true;
                        break;
                    }
                    b"decltype" => {
                        base = self.ast.parse(Some(child));
                        break;
                    }
                    _ => {}
                }
            }
            for child in named(node) {
                match child.kind().to_bytes() {
                    b"init_declarator" => self.initialized(child, base, infer),
                    b"identifier" => {
                        let name = self.ast.text(child);
                        if !name.is_null() && *name != 0 {
                            (self.bind)(self.scope, name, base);
                        }
                    }
                    b"pointer_declarator" => {
                        let (identifier, count) = pointer_end(Some(child));
                        let name = self.name(identifier);
                        if !name.is_null() {
                            let mut ty = base;
                            for _ in 0..count {
                                ty = self.ast.pointer(ty);
                            }
                            (self.bind)(self.scope, name, ty);
                        }
                    }
                    b"function_declarator" => {
                        self.bare_function_pointer(child, base)
                    }
                    b"array_declarator" => {
                        let name = self.name(child.field(c"declarator"));
                        if !name.is_null() {
                            let ty = cbm_type_slice(self.ast.arena.cast(), base);
                            (self.bind)(self.scope, name, ty);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    unsafe fn assignment(&self, node: Node<'_>) {
        // SAFETY: The token, variable names, and native pointer map remain live.
        unsafe {
            let simple = node
                .indexed_children()
                .filter(|child| !child.is_named())
                .any(|child| {
                    let token = self.ast.text(child);
                    !token.is_null() && libc::strcmp(token, c_str(c"=")) == 0
                });
            let left = node.field(c"left");
            let right = node.field(c"right");
            let name = self.name(left);
            if !name.is_null() && (self.pointer_find)(self.ast.native, name) >= 0
            {
                let target = if simple {
                    self.exact_target(right)
                } else {
                    null()
                };
                let target = if self.control_depth == 0 {
                    target
                } else {
                    null()
                };
                (self.pointer_update)(self.ast.native, name, target);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_bind_declaration(
    ctx: &Context,
    node: RawNode,
    assignment: bool,
) {
    // SAFETY: C lends the AST node, arena, and mutable binding state.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        if assignment {
            ctx.assignment(node)
        } else {
            ctx.declaration(node)
        }
    }
}
