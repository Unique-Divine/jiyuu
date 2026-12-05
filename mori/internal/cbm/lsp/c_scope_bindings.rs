//! C-family imports, aliases, and parameter and range bindings.

use std::ffi::{CStr, c_char, c_void};

use crate::c_declaration_bindings::{Context as Declarations, pointer_end};
use crate::c_member_lookup::{first_return, template_arg, type_name};
use crate::c_value_expr::named;
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    TYPE_NAMED, TYPE_SLICE, TYPE_TEMPLATE, Type, cbm_type_unknown,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, cbm_arena_sprintf, cbm_registry_lookup_type,
};
use crate::rust_rustdoc::cbm_type_reference;
use crate::ts_type_text::ffi::cbm_type_template;

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;
const TYPE_STRUCT: u32 = 8;

#[repr(C)]
struct Context {
    declarations: Declarations,
    namespace: Name,
    build_qn: unsafe extern "C" fn(*mut c_void, Name) -> Name,
    add_namespace: unsafe extern "C" fn(*mut c_void, Name),
    add_using: unsafe extern "C" fn(*mut c_void, Name, Name),
    add_namespace_alias: unsafe extern "C" fn(*mut c_void, Name, Name),
}

unsafe extern "C" {
    fn cbm_type_alias(arena: *mut Arena, name: Name, target: Type) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> *const RegisteredFunc;
}

fn qualified(kind: &[u8]) -> bool {
    matches!(kind, b"qualified_identifier" | b"scoped_identifier")
}

impl Context {
    unsafe fn using(&self, node: Node<'_>) {
        // SAFETY: C lends the node text and owns the namespace and using tables.
        unsafe {
            let ast = &self.declarations.ast;
            let text = ast.text(node);
            if text.is_null() {
                return;
            }
            if !libc::strstr(text, c_str(c"namespace")).is_null() {
                for child in named(node) {
                    let kind = child.kind().to_bytes();
                    if kind == b"identifier" || qualified(kind) {
                        let name = ast.text(child);
                        if !name.is_null() {
                            let name = (self.build_qn)(ast.native, name);
                            (self.add_namespace)(ast.native, name);
                        }
                    }
                }
            } else if !libc::strstr(text, c_str(c"enum")).is_null() {
                for child in named(node) {
                    let kind = child.kind().to_bytes();
                    if matches!(kind, b"identifier" | b"type_identifier")
                        || qualified(kind)
                    {
                        let name = ast.text(child);
                        if !name.is_null() {
                            self.using_enum(name);
                        }
                    }
                }
            } else {
                for child in named(node)
                    .filter(|child| qualified(child.kind().to_bytes()))
                {
                    let text = ast.text(child);
                    if !text.is_null() {
                        let name = (self.build_qn)(ast.native, text);
                        if !name.is_null() {
                            let dot = libc::strrchr(name, b'.'.into());
                            let short =
                                if dot.is_null() { name } else { dot.add(1) };
                            (self.add_using)(ast.native, short, name);
                        }
                    }
                }
            }
        }
    }

    unsafe fn using_enum(&self, spelling: Name) {
        // SAFETY: The registry owns its rows and the arena owns all formatted names.
        unsafe {
            let ast = &self.declarations.ast;
            let mut qn = (self.build_qn)(ast.native, spelling);
            let mut row = cbm_registry_lookup_type(ast.registry, qn);
            if row.is_null() && !ast.module.is_null() {
                qn = cbm_arena_sprintf(
                    ast.arena,
                    c_str(c"%s.%s"),
                    ast.module,
                    qn,
                );
                row = cbm_registry_lookup_type(ast.registry, qn);
            }
            if row.is_null() && !self.namespace.is_null() {
                qn = cbm_arena_sprintf(
                    ast.arena,
                    c_str(c"%s.%s"),
                    self.namespace,
                    spelling,
                );
                let _ = cbm_registry_lookup_type(ast.registry, qn);
            }
            (self.add_namespace)(ast.native, qn);
        }
    }

    unsafe fn alias(&self, name: Name, ty: Type) {
        // SAFETY: The parser lends the name and native storage owns the alias.
        unsafe {
            let ast = &self.declarations.ast;
            if !name.is_null() {
                let namespace = if self.namespace.is_null() {
                    ast.module
                } else {
                    self.namespace
                };
                let qualified = cbm_arena_sprintf(
                    ast.arena,
                    c_str(c"%s.%s"),
                    namespace,
                    name,
                );
                let alias = cbm_type_alias(ast.arena, qualified, ty);
                (self.declarations.bind)(self.declarations.scope, name, alias);
            }
        }
    }

    unsafe fn typedef(&self, node: Node<'_>) {
        // SAFETY: C lends the declarations and the type arena while processing the alias.
        unsafe {
            let mut target: Option<Type> = None;
            for child in named(node) {
                let kind = child.kind().to_bytes();
                if let Some(ty) = target {
                    if kind == b"type_identifier"
                        && (ty.is_null() || (*ty).kind != TYPE_STRUCT)
                    {
                        self.alias(self.declarations.ast.text(child), ty);
                    }
                } else if !matches!(kind, b"pointer_declarator" | b"identifier")
                {
                    target = Some(self.declarations.ast.parse(Some(child)));
                }
            }
        }
    }

    unsafe fn namespace_alias(&self, node: Node<'_>) {
        // SAFETY: The parser lends the name and target nodes and C copies their text.
        unsafe {
            let ast = &self.declarations.ast;
            let mut name = node.field(c"name");
            let mut target = node.field(c"value");
            if target.is_none() && node.named_child_count() >= 2 {
                name = node.named_child(0);
                target = node.named_child(node.named_child_count() - 1);
            }
            if let (Some(name), Some(target)) = (name, target) {
                let name = ast.text(name);
                let target = ast.text(target);
                if !name.is_null() && !target.is_null() {
                    let target = (self.build_qn)(ast.native, target);
                    (self.add_namespace_alias)(ast.native, name, target);
                }
            }
        }
    }

    unsafe fn element(&self, container: Type) -> Type {
        // SAFETY: The native resolver lends the type and method rows returned by lookup.
        unsafe {
            let ast = &self.declarations.ast;
            let Some(container) = container.as_ref() else {
                return cbm_type_unknown();
            };
            match container.kind {
                TYPE_SLICE => return container.data.element,
                TYPE_TEMPLATE => {
                    let template = container.data.template;
                    if template.count > 0 {
                        let first = template_arg(template, 0);
                        if template.count >= 2
                            && !template.name.is_null()
                            && (!libc::strstr(template.name, c_str(c"map"))
                                .is_null()
                                || !libc::strstr(template.name, c_str(c"Map"))
                                    .is_null())
                        {
                            let args = [
                                first,
                                template_arg(template, 1),
                                std::ptr::null(),
                            ];
                            written(args.as_ptr(), args.len());
                            return cbm_type_template(
                                ast.arena.cast(),
                                c_str(c"std.pair"),
                                args.as_ptr(),
                                2,
                            );
                        }
                        return first;
                    }
                }
                TYPE_NAMED => {
                    let begin = c_lookup_member(
                        ast.native,
                        container.data.name,
                        c_str(c"begin"),
                    );
                    if let Some(iter) = first_return(begin) {
                        let name = type_name(iter);
                        if !name.is_null() {
                            let deref = c_lookup_member(
                                ast.native,
                                name,
                                c_str(c"operator*"),
                            );
                            if let Some(ty) = first_return(deref) {
                                return ty;
                            }
                        }
                    }
                }
                _ => {}
            }
            cbm_type_unknown()
        }
    }

    unsafe fn range(&self, node: Node<'_>) {
        // SAFETY: The range fields borrow the source tree and C owns scope bindings.
        unsafe {
            let binder = &self.declarations;
            let decl = node.field(c"declarator");
            let ty = node.field(c"type");
            let source = node.field(c"right");
            let mut element = self.element(binder.ast.eval(source));
            if let Some(explicit) = ty.filter(|ty| {
                !matches!(
                    ty.kind().to_bytes(),
                    b"placeholder_type_specifier" | b"auto"
                )
            }) {
                element = binder.ast.parse(Some(explicit));
            }
            if let Some(mut decl) = decl {
                if decl.kind() == c"reference_declarator" {
                    decl = decl.named_child(0).unwrap_or(decl);
                }
                if decl.kind() == c"structured_binding_declarator" {
                    binder.decompose(decl, element);
                } else {
                    let name = binder.name(Some(decl));
                    if !name.is_null() {
                        (binder.bind)(binder.scope, name, element);
                    }
                }
            }
        }
    }

    unsafe fn parameter(&self, node: Node<'_>) {
        // SAFETY: The declarations, parameter type, and scope are borrowed from C.
        unsafe {
            let binder = &self.declarations;
            let Some(ty) = node.field(c"type") else {
                return;
            };
            let mut ty = binder.ast.parse(Some(ty));
            let Some(decl) = node.field(c"declarator") else {
                return;
            };
            let name = match decl.kind().to_bytes() {
                b"identifier" => binder.ast.text(decl),
                b"pointer_declarator" => {
                    let (identifier, depth) = pointer_end(Some(decl));
                    let name = binder.name(identifier);
                    if !name.is_null() {
                        for _ in 0..depth {
                            ty = binder.ast.pointer(ty);
                        }
                    }
                    name
                }
                b"reference_declarator" => {
                    let name = binder.name(decl.named_child(0));
                    if !name.is_null() {
                        ty = cbm_type_reference(binder.ast.arena.cast(), ty);
                    }
                    name
                }
                _ => return,
            };
            if !name.is_null() {
                (binder.bind)(binder.scope, name, ty);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_bind_scope_statement(
    ctx: &Context,
    node: RawNode,
    kind: Name,
) {
    // SAFETY: C lends a live grammar kind and statement node.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        match CStr::from_ptr(kind).to_bytes() {
            b"using_declaration" => ctx.using(node),
            b"alias_declaration" => {
                if let (Some(name), Some(ty)) =
                    (node.field(c"name"), node.field(c"type"))
                {
                    let name = ctx.declarations.ast.text(name);
                    let ty = ctx.declarations.ast.parse(Some(ty));
                    if !ty.is_null() {
                        ctx.alias(name, ty);
                    }
                }
            }
            b"type_definition" => ctx.typedef(node),
            b"namespace_alias_definition" => ctx.namespace_alias(node),
            b"for_range_loop" => ctx.range(node),
            b"parameter_declaration" => ctx.parameter(node),
            _ => {}
        }
    }
}
