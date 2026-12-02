//! Evaluate expression types for PHP receiver and scope resolution.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::slice;

use crate::ffi_output;
use crate::go_eval::native::{
    TYPE_NAMED, Template, Type, TypeView, cbm_type_builtin, cbm_type_named,
    cbm_type_unknown, view_template, view_type,
};
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, cbm_arena_alloc, cbm_arena_sprintf, cbm_arena_strdup,
    cbm_registry_lookup_func,
};
use crate::php_callable_sites::is_first_class_callable;
use crate::php_calls::first_short_function;
use crate::php_doc_type::cbm_type_template;
use crate::php_field_storage::cbm_php_field_type;
use crate::php_names::{ScopeView, cbm_php_scope_view, php_resolve_class_name};
use crate::php_resolver::native::{
    PhpContext, cbm_php_node_text, php_lookup_method,
};
use crate::php_type_node::cbm_php_parse_type_node;
use crate::php_use_table::{FUNCTION, cbm_php_find_use};

impl Template {
    fn value(&self) -> Option<Type> {
        if self.args.is_null() {
            return None;
        }
        let first = unsafe { *self.args };
        if first.is_null() {
            return None;
        }
        let second = unsafe { *self.args.add(1) };
        Some(if second.is_null() { first } else { second })
    }
}

/// # Safety
/// A non-null type must belong to the live file arena or registry.
pub(crate) unsafe fn template_value(ty: Type) -> Option<Type> {
    unsafe { view_template(ty) }?.value()
}

unsafe extern "C" {
    fn cbm_php_eval_depth(ctx: *mut PhpContext) -> *mut c_int;
    fn cbm_php_function_signature(row: *const RegisteredFunc) -> Type;
    fn cbm_php_template_parameters(
        ctx: *mut PhpContext,
        class: *const c_char,
    ) -> *const *const c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

unsafe fn named_receiver(ty: Type) -> Option<*const c_char> {
    // SAFETY: The named discriminator permits the name read, including a null name.
    unsafe {
        (!ty.is_null() && (*ty).kind == TYPE_NAMED).then(|| (*ty).data.name)
    }
}

/// # Safety
/// The context and node must belong to the same live source file.
pub(super) unsafe fn eval_receiver(
    ctx: *mut PhpContext,
    node: &RawNode,
) -> *const c_char {
    // SAFETY: Evaluation borrows the node and returns a file- or registry-owned type.
    unsafe {
        ffi_output::written(node, 1);
        let ty = cbm_php_eval_expression(ctx, node);
        named_receiver(ty).unwrap_or_else(|| {
            view_template(ty).map_or(ptr::null(), |row| row.name)
        })
    }
}

/// # Safety
/// The context and node must belong to the same live source file.
pub(super) unsafe fn eval_named_receiver(
    ctx: *mut PhpContext,
    node: &RawNode,
) -> Option<*const c_char> {
    // SAFETY: A named result lends its qualified name to the caller.
    unsafe {
        ffi_output::written(node, 1);
        let ty = cbm_php_eval_expression(ctx, node);
        named_receiver(ty)
    }
}

const EVAL_MAX_DEPTH: c_int = 32;

struct Eval {
    ctx: *mut PhpContext,
    view: ScopeView,
}

fn known(ty: Type) -> bool {
    !matches!(unsafe { view_type(ty) }, TypeView::Unknown)
}

fn result_or_unknown(ty: Type) -> Type {
    if ty.is_null() {
        unsafe { cbm_type_unknown() }
    } else {
        ty
    }
}

/// # Safety
/// A non-null row must belong to the live registry.
pub(crate) unsafe fn first_return(row: *const RegisteredFunc) -> Type {
    let sig = unsafe { cbm_php_function_signature(row) };
    if let TypeView::Function(sig) = unsafe { view_type(sig) } {
        sig.returns().next().unwrap_or(ptr::null())
    } else {
        ptr::null()
    }
}

/// # Safety
/// The type, arena, and null-terminated parameter names live through this
/// call. The argument slice contains the receiver's initialized type slots.
unsafe fn substitute(
    arena: *mut Arena,
    ty: Type,
    params: *const *const c_char,
    args: &[Type],
) -> Type {
    if let TypeView::Named(name) = unsafe { view_type(ty) } {
        for (i, &argument) in args.iter().enumerate() {
            let parameter = unsafe { *params.add(i) };
            if parameter.is_null() {
                break;
            }
            if unsafe { CStr::from_ptr(parameter) } == name {
                return if argument.is_null() { ty } else { argument };
            }
        }
        return ty;
    }
    let Some(template) = (unsafe { view_template(ty) }) else {
        return ty;
    };
    if template.args.is_null() || template.count <= 0 {
        return ty;
    }
    let count = template.count as usize;
    let Some(bytes) = count.checked_mul(size_of::<Type>()) else {
        return ty;
    };
    let values = unsafe { cbm_arena_alloc(arena, bytes) }.cast::<Type>();
    if values.is_null() {
        return ty;
    }
    // The native template's explicit count includes any null argument slots.
    let inner = unsafe { slice::from_raw_parts(template.args, count) };
    for (i, &argument) in inner.iter().enumerate() {
        unsafe {
            values
                .add(i)
                .write(substitute(arena, argument, params, args))
        };
    }
    unsafe {
        cbm_ffi_mark_written(values.cast(), bytes);
        cbm_type_template(arena.cast(), template.name, values, template.count)
    }
}

/// # Safety
/// The arena, type, and null-terminated parameter names stay live, and an
/// array of arg_count type pointers if args is non-null.
unsafe fn substitute_type(
    arena: *mut Arena,
    ty: Type,
    params: *const *const c_char,
    args: *const Type,
    arg_count: c_int,
) -> Type {
    if params.is_null() || args.is_null() || arg_count <= 0 {
        return ty;
    }
    let args = unsafe { slice::from_raw_parts(args, arg_count as usize) };
    unsafe { substitute(arena, ty, params, args) }
}

impl Eval {
    fn text(&self, node: Node<'_>) -> *const c_char {
        unsafe { cbm_php_node_text(self.ctx, node.as_raw()) }
    }

    fn named(&self, name: *const c_char) -> Type {
        unsafe { cbm_type_named(self.view.arena.cast(), name) }
    }

    fn builtin(&self, name: &CStr) -> Type {
        unsafe { cbm_type_builtin(self.view.arena.cast(), name.as_ptr()) }
    }

    fn scope_class(&self, node: Node<'_>) -> *const c_char {
        let name = self.text(node);
        unsafe { php_resolve_class_name(self.ctx, name) }
    }

    fn variable(&self, node: Node<'_>) -> Type {
        let name = self.text(node);
        if name.is_null() {
            return ptr::null();
        }
        let name = unsafe { CStr::from_ptr(name) };
        let strip = usize::from(name.to_bytes().starts_with(b"$"));
        if &name.to_bytes()[strip..] == b"this" {
            if self.view.enclosing_class.is_null() {
                ptr::null()
            } else {
                self.named(self.view.enclosing_class)
            }
        } else {
            unsafe {
                cbm_scope_lookup(
                    self.view.scope.cast(),
                    name.as_ptr().add(strip),
                )
            }
        }
    }

    fn new_object(&self, node: Node<'_>) -> Type {
        let name = node.field(c"name").or_else(|| {
            node.named_children().find(|child| {
                matches!(child.kind().to_bytes(), b"name" | b"qualified_name")
            })
        });
        let Some(name) = name else {
            return ptr::null();
        };
        let class = self.scope_class(name);
        if class.is_null() {
            ptr::null()
        } else {
            self.named(class)
        }
    }

    fn function(&self, call: Node<'_>) -> Type {
        let Some(function) = call.field(c"function") else {
            return ptr::null();
        };
        let name = self.text(function);
        if name.is_null() {
            return ptr::null();
        }
        let alias = unsafe { cbm_php_find_use(self.ctx, name, FUNCTION) };
        let qn: *const c_char = if !alias.is_null() {
            alias
        } else if !self.view.namespace.is_null()
            && unsafe { *self.view.namespace } != 0
        {
            unsafe {
                cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    self.view.namespace,
                    name,
                )
            }
        } else {
            unsafe { cbm_arena_strdup(self.view.arena, name) }
        };
        let mut row =
            unsafe { cbm_registry_lookup_func(self.view.registry, qn) };
        if row.is_null() && !self.view.module.is_null() {
            let qn = unsafe {
                cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    self.view.module,
                    name,
                )
            };
            row = unsafe { cbm_registry_lookup_func(self.view.registry, qn) };
        }
        if row.is_null() && !self.view.registry.is_null() {
            row = unsafe { first_short_function(self.ctx, name) };
        }
        unsafe { first_return(row) }
    }

    fn method(&self, class: *const c_char, name: *const c_char) -> Type {
        let row = unsafe { php_lookup_method(&*self.ctx, class, name) };
        unsafe { first_return(row) }
    }

    fn member_call(&self, call: Node<'_>) -> Type {
        let Some(name) = call.field(c"name") else {
            return ptr::null();
        };
        let name = self.text(name);
        if name.is_null() {
            return ptr::null();
        }
        if call.kind() == c"scoped_call_expression" {
            let Some(scope) = call.field(c"scope") else {
                return ptr::null();
            };
            let class = self.scope_class(scope);
            return if class.is_null() {
                ptr::null()
            } else {
                self.method(class, name)
            };
        }

        let receiver = self.eval(call.field(c"object"));
        if let Some(template) = unsafe { view_template(receiver) } {
            let result = self.method(template.name, name);
            if !result.is_null() {
                return unsafe {
                    let params =
                        cbm_php_template_parameters(self.ctx, template.name);
                    substitute_type(
                        self.view.arena,
                        result,
                        params,
                        template.args,
                        template.count,
                    )
                };
            }
            return result;
        }
        if let TypeView::Named(class) = unsafe { view_type(receiver) } {
            self.method(class.as_ptr(), name)
        } else {
            ptr::null()
        }
    }

    fn class_field(&self, node: Node<'_>) -> Type {
        let mut children = node.named_children();
        let (Some(scope), Some(member)) = (children.next(), children.next())
        else {
            return ptr::null();
        };
        let class_text = self.text(scope);
        let name = self.text(member);
        if class_text.is_null() || name.is_null() {
            return ptr::null();
        }
        let class = unsafe { php_resolve_class_name(self.ctx, class_text) };
        if class.is_null() {
            return ptr::null();
        }
        unsafe { cbm_php_field_type(self.ctx, class, name) }
    }

    fn member_access(&self, node: Node<'_>) -> Type {
        let (Some(object), Some(field)) =
            (node.field(c"object"), node.field(c"name"))
        else {
            return ptr::null();
        };
        if let TypeView::Named(class) =
            unsafe { view_type(self.eval(Some(object))) }
        {
            let name = self.text(field);
            unsafe { cbm_php_field_type(self.ctx, class.as_ptr(), name) }
        } else {
            ptr::null()
        }
    }

    fn subscript(&self, node: Node<'_>) -> Type {
        let object = node
            .field(c"dereferencable")
            .or_else(|| node.named_children().next());
        let receiver = self.eval(object);
        if let Some(template) = unsafe { view_template(receiver) } {
            return template.value().unwrap_or(ptr::null());
        }
        if let TypeView::Named(class) = unsafe { view_type(receiver) } {
            self.method(class.as_ptr(), c"offsetGet".as_ptr())
        } else {
            ptr::null()
        }
    }

    fn match_result(&self, node: Node<'_>) -> Type {
        for block in node
            .named_children()
            .filter(|child| child.kind() == c"match_block")
        {
            for arm in block.named_children().filter(|child| {
                matches!(
                    child.kind().to_bytes(),
                    b"match_conditional_expression"
                        | b"match_default_expression"
                )
            }) {
                let value = arm
                    .field(c"return_expression")
                    .or_else(|| arm.field(c"value"))
                    .or_else(|| arm.named_children().last());
                let result = self.eval(value);
                if known(result) {
                    return result;
                }
            }
        }
        ptr::null()
    }

    fn conditional(&self, node: Node<'_>) -> Type {
        let mut then = node.field(c"body");
        let otherwise = node.field(c"alternative");
        if then.is_none() || otherwise.is_none() {
            then = node.field(c"consequence");
        }
        let ty = self.eval(then);
        if known(ty) { ty } else { self.eval(otherwise) }
    }

    fn eval_node(&self, node: Node<'_>) -> Type {
        let kind = node.kind().to_bytes();
        match kind {
            b"variable_name" => self.variable(node),
            b"object_creation_expression" => self.new_object(node),
            b"function_call_expression"
            | b"member_call_expression"
            | b"nullsafe_member_call_expression"
            | b"scoped_call_expression" => {
                if is_first_class_callable(node) {
                    self.named(c"Closure".as_ptr())
                } else if kind == b"function_call_expression" {
                    self.function(node)
                } else {
                    self.member_call(node)
                }
            }
            b"assignment_expression" => self.eval(node.field(c"right")),
            b"cast_expression" => {
                node.field(c"type").map_or(ptr::null(), |ty| unsafe {
                    cbm_php_parse_type_node(
                        self.ctx,
                        self.view.arena.cast(),
                        ty.as_raw(),
                    )
                })
            }
            b"parenthesized_expression" | b"clone_expression" => {
                self.eval(node.named_children().next())
            }
            b"class_constant_access_expression"
            | b"scoped_property_access_expression" => self.class_field(node),
            b"subscript_expression" => self.subscript(node),
            b"match_expression" => self.match_result(node),
            b"conditional_expression" => self.conditional(node),
            b"encapsed_string" | b"string" | b"string_value" | b"heredoc" => {
                self.builtin(c"string")
            }
            b"integer" => self.builtin(c"int"),
            b"float" => self.builtin(c"float"),
            b"boolean" | b"true" | b"false" => self.builtin(c"bool"),
            b"null" => self.builtin(c"null"),
            b"member_access_expression"
            | b"nullsafe_member_access_expression" => self.member_access(node),
            _ => ptr::null(),
        }
    }

    fn eval(&self, node: Option<Node<'_>>) -> Type {
        let Some(node) = node else {
            return unsafe { cbm_type_unknown() };
        };
        let depth = unsafe { cbm_php_eval_depth(self.ctx) };
        if unsafe { *depth } >= EVAL_MAX_DEPTH {
            return unsafe { cbm_type_unknown() };
        }
        // Keep the pointer raw while recursive evaluation uses the same counter.
        unsafe { *depth += 1 };
        let ty = self.eval_node(node);
        unsafe { *depth -= 1 };
        result_or_unknown(ty)
    }
}

/// # Safety
/// C supplies the file context and a node parsed from its source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_eval_expression(
    ctx: *mut PhpContext,
    node: &RawNode,
) -> Type {
    if node.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    let view = unsafe { cbm_php_scope_view(ctx) };
    Eval { ctx, view }.eval(Some(unsafe { Node::from_root(node) }))
}
