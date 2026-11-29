//! Bind types observed in PHP assignments, foreach loops, and catch clauses.

use std::ffi::{CStr, c_char, c_void};

use crate::go_eval::native::{Type, TypeView, cbm_type_unknown, view_type};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::php_expr::{cbm_php_eval_expression, first_return, template_value};
use crate::php_names::{ScopeView, cbm_php_scope_view};
use crate::php_resolver::native::{PhpContext, php_lookup_method};
use crate::php_scopes::variable_name;
use crate::php_type_node::cbm_php_parse_type_node;

unsafe extern "C" {
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_scope_lookup(scope: *const c_void, name: *const c_char) -> Type;
    fn cbm_php_is_receiver_type(ty: Type) -> bool;
}

struct Bindings {
    ctx: *mut PhpContext,
    view: ScopeView,
}

impl Bindings {
    fn name(&self, node: Node<'_>) -> *const c_char {
        unsafe { variable_name(self.ctx, node) }
    }

    fn bind(&self, name: *const c_char, ty: Type) {
        if !name.is_null() {
            unsafe { cbm_scope_bind(self.view.scope, name, ty) };
        }
    }

    fn eval(&self, node: Node<'_>) -> Type {
        unsafe { cbm_php_eval_expression(self.ctx, node.as_raw()) }
    }

    fn assignment(&self, node: Node<'_>) {
        let (Some(left), Some(right)) =
            (node.field(c"left"), node.field(c"right"))
        else {
            return;
        };
        if left.kind() != c"variable_name" {
            return;
        }
        let name = self.name(left);
        if name.is_null() || unsafe { CStr::from_ptr(name) } == c"this" {
            return;
        }
        let ty = self.eval(right);
        match unsafe { view_type(ty) } {
            TypeView::Unknown => return,
            TypeView::Builtin(builtin) if builtin == c"null" => {
                let previous =
                    unsafe { cbm_scope_lookup(self.view.scope, name) };
                // Preserve the existing PHPDoc type when the variable is initialized to null.
                if unsafe { cbm_php_is_receiver_type(previous) } {
                    return;
                }
            }
            _ => {}
        }
        self.bind(name, ty);
    }

    fn element_type(&self, iterable: Node<'_>) -> Type {
        let ty = self.eval(iterable);
        if let Some(value) = unsafe { template_value(ty) } {
            return value;
        }
        if let TypeView::Named(class) = unsafe { view_type(ty) } {
            let row = unsafe {
                php_lookup_method(
                    &*self.ctx,
                    class.as_ptr(),
                    c"current".as_ptr(),
                )
            };
            let result = unsafe { first_return(row) };
            if !result.is_null() {
                return result;
            }
        }
        unsafe { cbm_type_unknown() }
    }

    fn foreach(&self, node: Node<'_>) {
        let mut children = node.named_children().take_while(|child| {
            !matches!(
                child.kind().to_bytes(),
                b"compound_statement"
                    | b"colon_block"
                    | b"expression_statement"
                    | b"echo_statement"
                    | b"return_statement"
                    | b"if_statement"
                    | b"for_statement"
                    | b"while_statement"
                    | b"switch_statement"
                    | b"try_statement"
            )
        });
        let Some(iterable) = children.next() else {
            return;
        };
        let vars = children.flat_map(|child| {
            let direct = (child.kind() == c"variable_name").then_some(child);
            let pair = (child.kind() == c"pair").then_some(child);
            direct.into_iter().chain(pair.into_iter().flat_map(|node| {
                node.named_children()
                    .filter(|part| part.kind() == c"variable_name")
            }))
        });
        let mut vars = vars.take(4).peekable();
        let item = self.element_type(iterable);
        let unknown = unsafe { cbm_type_unknown() };
        while let Some(var) = vars.next() {
            let ty = if vars.peek().is_none() { item } else { unknown };
            self.bind(self.name(var), ty);
        }
    }

    fn catch(&self, node: Node<'_>) {
        let mut caught_type = None;
        let mut variable = None;
        for child in node.named_children() {
            match child.kind().to_bytes() {
                b"type_list" => caught_type = Some(child),
                b"variable_name" => variable = Some(child),
                _ => {}
            }
        }
        let Some(variable) = variable else {
            return;
        };
        let name = self.name(variable);
        if name.is_null() {
            return;
        }
        let ty = caught_type
            .and_then(|clauses| clauses.named_children().next())
            .map_or_else(
                || unsafe { cbm_type_unknown() },
                |clause| unsafe {
                    cbm_php_parse_type_node(
                        self.ctx,
                        self.view.arena.cast(),
                        clause.as_raw(),
                    )
                },
            );
        self.bind(name, ty);
    }
}

/// # Safety
/// C supplies a live file context and the parsed statement.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_bind_statement(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    if node.is_null() {
        return;
    }
    let node = unsafe { Node::from_root(node) };
    let view = unsafe { cbm_php_scope_view(ctx) };
    let pass = Bindings { ctx, view };
    match node.kind().to_bytes() {
        b"assignment_expression" => pass.assignment(node),
        b"foreach_statement" => pass.foreach(node),
        b"catch_clause" => pass.catch(node),
        _ => {}
    }
}
