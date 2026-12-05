//! Value expression types for C and C++.

use std::ffi::{CStr, c_char, c_void};
use std::mem::size_of;
use std::ptr::null;

use crate::c_member_lookup::{
    REFERENCE, first_return, substitute_implicit, substitute_receiver,
    template_arg, type_name,
};
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    TYPE_PARAM, TYPE_POINTER, TYPE_SLICE, TYPE_TEMPLATE, Type, cbm_type_builtin,
    cbm_type_func, cbm_type_pointer, cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_alloc,
    cbm_registry_lookup_method,
};

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;
type ReadType = unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type;

#[repr(C)]
pub(crate) struct Context {
    pub(crate) native: *mut c_void,
    pub(crate) arena: *mut Arena,
    pub(crate) registry: *const TypeRegistry,
    pub(crate) module: Name,
    evaluate: ReadType,
    parse: ReadType,
    text: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Name,
}

unsafe extern "C" {
    fn cbm_type_deref(ty: Type) -> Type;
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> *const RegisteredFunc;
}

pub(crate) fn named(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.named_child_count()).filter_map(move |i| node.named_child(i))
}

impl Context {
    pub(crate) unsafe fn eval(&self, node: Option<Node<'_>>) -> Type {
        // SAFETY: The node borrows a live tree and the callback uses the current C scope.
        unsafe {
            let Some(node) = node else {
                return cbm_type_unknown();
            };
            written(node.as_raw(), 1);
            (self.evaluate)(self.native, node.as_raw())
        }
    }

    pub(crate) unsafe fn parse(&self, node: Option<Node<'_>>) -> Type {
        // SAFETY: The node borrows a live tree and the callback uses the current C scope.
        unsafe {
            let Some(node) = node else {
                return cbm_type_unknown();
            };
            written(node.as_raw(), 1);
            (self.parse)(self.native, node.as_raw())
        }
    }

    pub(crate) unsafe fn text(&self, node: Node<'_>) -> Name {
        // SAFETY: The node borrows a live tree. The callback gives the text arena lifetime.
        unsafe {
            written(node.as_raw(), 1);
            (self.text)(self.native, node.as_raw())
        }
    }

    unsafe fn operator(
        &self,
        node: Node<'_>,
        skip_missing: bool,
    ) -> Option<&CStr> {
        // SAFETY: Text returned by the callback is a terminated arena string.
        unsafe {
            for token in
                node.indexed_children().filter(|child| !child.is_named())
            {
                let text = self.text(token);
                if !text.is_null() {
                    return Some(CStr::from_ptr(text));
                }
                if !skip_missing {
                    break;
                }
            }
            None
        }
    }

    unsafe fn builtin(&self, name: &CStr) -> Type {
        // SAFETY: C borrows a terminated string and a live arena.
        unsafe { cbm_type_builtin(self.arena.cast(), c_str(name)) }
    }

    pub(crate) unsafe fn pointer(&self, elem: Type) -> Type {
        // SAFETY: C constructs this type in the live resolver arena.
        unsafe { cbm_type_pointer(self.arena.cast(), elem) }
    }

    unsafe fn subscript(&self, array: Type) -> Type {
        // SAFETY: All types and registry rows are borrowed from the C resolver.
        unsafe {
            let Some(array_type) = array.as_ref() else {
                return cbm_type_unknown();
            };
            if matches!(array_type.kind, TYPE_POINTER | TYPE_SLICE) {
                return array_type.data.element;
            }
            let receiver = type_name(c_simplify_type(self.native, array, false));
            if !receiver.is_null()
                && let Some(ret) = first_return(cbm_registry_lookup_method(
                    self.registry,
                    receiver,
                    c_str(c"operator[]"),
                ))
            {
                let ret = lvalue_element(ret);
                if (*ret).kind == TYPE_PARAM && array_type.kind == TYPE_TEMPLATE
                {
                    let template = array_type.data.template;
                    let first = template_arg(template, 0);
                    return substitute_implicit(
                        self.arena,
                        ret,
                        [first, first, template_arg(template, 1)],
                    );
                }
                return ret;
            }
            cbm_type_unknown()
        }
    }

    unsafe fn deref(&self, operand: Type) -> Type {
        // SAFETY: All types and registry rows are borrowed from the C resolver.
        unsafe {
            let base = c_simplify_type(self.native, operand, false);
            if let Some(base_type) = base.as_ref()
                && base_type.kind == TYPE_TEMPLATE
            {
                let template = base_type.data.template;
                let method = c_lookup_member(
                    self.native,
                    template.name,
                    c_str(c"operator*"),
                );
                if let Some(ret) = first_return(method) {
                    return lvalue_element(substitute_receiver(
                        self.arena,
                        self.registry,
                        self.module,
                        template,
                        ret,
                    ));
                }
            }
            cbm_type_deref(base)
        }
    }

    unsafe fn unary(&self, node: Node<'_>, pointer: bool) -> Type {
        // SAFETY: The node borrows the native source tree and scope.
        unsafe {
            let operand = node.field(c"argument").or_else(|| {
                if pointer {
                    None
                } else {
                    node.field(c"operand")
                }
            });
            let Some(operand) = operand else {
                return cbm_type_unknown();
            };
            match self.operator(node, !pointer).map(CStr::to_bytes) {
                Some(b"*") => self.deref(self.eval(Some(operand))),
                Some(b"&") => self.pointer(self.eval(Some(operand))),
                Some(b"!" | b"~" | b"-" | b"+") if !pointer => {
                    self.eval(Some(operand))
                }
                _ => cbm_type_unknown(),
            }
        }
    }

    unsafe fn lambda(&self, node: Node<'_>) -> Type {
        // SAFETY: The node borrows a live tree. Native type constructors own their arena storage.
        unsafe {
            let trailing = node.field(c"declarator").and_then(|decl| {
                named(decl).find(|child| child.kind() == c"trailing_return_type")
            });
            let mut ret = if let Some(trailing) = trailing {
                self.parse(Some(trailing.named_child(0).unwrap_or(trailing)))
            } else {
                null()
            };
            if (ret.is_null() || cbm_type_is_unknown(ret))
                && let Some(stmt) = node.field(c"body").and_then(|body| {
                    named(body).find(|child| child.kind() == c"return_statement")
                })
                && let Some(value) = stmt.named_child(0)
            {
                ret = self.eval(Some(value));
            }
            let mut returns = null();
            if !ret.is_null() && !cbm_type_is_unknown(ret) {
                let vector = cbm_arena_alloc(self.arena, 2 * size_of::<Type>())
                    .cast::<Type>();
                if !vector.is_null() {
                    vector.write(ret);
                    vector.add(1).write(null());
                    written(vector, 2);
                    returns = vector;
                }
            }
            cbm_type_func(self.arena.cast(), null(), null(), returns)
        }
    }

    unsafe fn await_type(&self, node: Node<'_>) -> Type {
        // SAFETY: The expression and its receiver types are borrowed from C.
        unsafe {
            let Some(operand) = node.named_child(0) else {
                return cbm_type_unknown();
            };
            let operand =
                c_simplify_type(self.native, self.eval(Some(operand)), false);
            if let Some(ty) = operand.as_ref()
                && ty.kind == TYPE_TEMPLATE
                && ty.data.template.count > 0
            {
                return template_arg(ty.data.template, 0);
            }
            let receiver = type_name(operand);
            if !receiver.is_null()
                && let Some(ret) = first_return(c_lookup_member(
                    self.native,
                    receiver,
                    c_str(c"await_resume"),
                ))
            {
                return ret;
            }
            cbm_type_unknown()
        }
    }

    unsafe fn number(&self, node: Node<'_>) -> Type {
        // SAFETY: The arena owns the NUL-terminated token text.
        unsafe {
            let mut byte = self.text(node);
            if !byte.is_null() {
                while *byte != 0 {
                    if matches!(
                        (*byte).to_ne_bytes()[0],
                        b'.' | b'f' | b'F' | b'e' | b'E'
                    ) {
                        return self.builtin(c"double");
                    }
                    byte = byte.add(1);
                }
            }
            self.builtin(c"int")
        }
    }
}

unsafe fn lvalue_element(ty: Type) -> Type {
    // SAFETY: Only an lvalue reference uses the corresponding union member.
    unsafe {
        if (*ty).kind == REFERENCE {
            (*ty).data.element
        } else {
            ty
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_value_expr(
    ctx: &Context,
    node: RawNode,
    kind: Name,
) -> Type {
    // SAFETY: C supplies live context, AST node, and grammar kind.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        match CStr::from_ptr(kind).to_bytes() {
            b"new_expression" => {
                let ty = node.field(c"type").or_else(|| {
                    named(node).find(|child| {
                        matches!(
                            child.kind().to_bytes(),
                            b"type_identifier"
                                | b"template_type"
                                | b"scoped_type_identifier"
                                | b"primitive_type"
                        )
                    })
                });
                ctx.pointer(ctx.parse(ty))
            }
            b"subscript_expression" => {
                let Some(array) = node.field(c"argument") else {
                    return cbm_type_unknown();
                };
                ctx.subscript(ctx.eval(Some(array)))
            }
            b"cast_expression" => ctx.parse(node.field(c"type").or_else(|| {
                node.named_child(0)
                    .filter(|child| child.kind() == c"type_descriptor")
            })),
            b"static_cast_expression"
            | b"dynamic_cast_expression"
            | b"reinterpret_cast_expression"
            | b"const_cast_expression"
            | b"compound_literal_expression" => ctx.parse(node.field(c"type")),
            b"unary_expression" => ctx.unary(node, false),
            b"pointer_expression" => ctx.unary(node, true),
            b"update_expression" => ctx.eval(node.field(c"argument")),
            b"binary_expression" => {
                let left = node.field(c"left");
                if matches!(
                    ctx.operator(node, false).map(CStr::to_bytes),
                    Some(
                        b"=="
                            | b"!="
                            | b"<"
                            | b">"
                            | b"<="
                            | b">="
                            | b"&&"
                            | b"||"
                    )
                ) {
                    ctx.builtin(c"bool")
                } else {
                    ctx.eval(left)
                }
            }
            b"conditional_expression" => ctx.eval(node.field(c"consequence")),
            b"parenthesized_expression" => ctx.eval(node.named_child(0)),
            b"comma_expression" => ctx.eval(node.field(c"right")),
            b"sizeof_expression" | b"alignof_expression" => {
                ctx.builtin(c"size_t")
            }
            b"lambda_expression" => ctx.lambda(node),
            b"co_await_expression" => ctx.await_type(node),
            b"fold_expression" => named(node)
                .map(|child| ctx.eval(Some(child)))
                .find(|&ty| !cbm_type_is_unknown(ty))
                .unwrap_or_else(|| cbm_type_unknown()),
            b"generic_expression" => (1..node.named_child_count())
                .filter_map(|i| node.named_child(i))
                .filter_map(|assoc| {
                    assoc
                        .named_child_count()
                        .checked_sub(1)
                        .and_then(|last| assoc.named_child(last))
                })
                .map(|child| ctx.eval(Some(child)))
                .find(|&ty| !cbm_type_is_unknown(ty))
                .unwrap_or_else(|| cbm_type_unknown()),
            b"number_literal" => ctx.number(node),
            b"string_literal"
            | b"concatenated_string"
            | b"raw_string_literal" => ctx.pointer(ctx.builtin(c"char")),
            b"char_literal" => ctx.builtin(c"char"),
            b"true" | b"false" | b"requires_expression" => ctx.builtin(c"bool"),
            b"null" | b"nullptr" => ctx.pointer(cbm_type_unknown()),
            b"assignment_expression" => ctx.eval(node.field(c"left")),
            _ => cbm_type_unknown(),
        }
    }
}
