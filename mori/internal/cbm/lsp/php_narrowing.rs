//! Apply PHP predicate narrowing during an LSP body walk.

use std::ffi::{CStr, c_char, c_void};

use crate::go_eval::native::{Type, cbm_type_builtin, cbm_type_named};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::Arena;
use crate::php_body_walk::arguments;
use crate::php_file_walk::cbm_php_visit_file_statement;
use crate::php_names::{cbm_php_scope_view, php_resolve_class_name};
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_scopes::variable_name;

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, value: *const c_char) -> *mut c_char;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_php_swap_scope(
        ctx: *mut PhpContext,
        scope: *mut c_void,
    ) -> *mut c_void;
}

#[derive(Clone, Copy)]
struct Binding {
    name: *const c_char,
    ty: Type,
}

impl Binding {
    fn apply(self, scope: *mut c_void) {
        if !self.name.is_null() && !self.ty.is_null() {
            unsafe { cbm_scope_bind(scope, self.name, self.ty) };
        }
    }
}

fn predicate_builtin(name: &CStr) -> Option<&'static CStr> {
    match name.to_bytes() {
        b"is_string" => Some(c"string"),
        b"is_int" | b"is_integer" | b"is_long" => Some(c"int"),
        b"is_float" | b"is_double" | b"is_real" | b"is_numeric" => {
            Some(c"float")
        }
        b"is_bool" => Some(c"bool"),
        b"is_array" => Some(c"array"),
        b"is_object" => Some(c"object"),
        b"is_callable" => Some(c"callable"),
        b"is_iterable" | b"is_countable" => Some(c"iterable"),
        b"is_resource" => Some(c"resource"),
        _ => None,
    }
}

fn is_terminator(stmt: Node<'_>) -> bool {
    match stmt.kind().to_bytes() {
        b"return_statement" | b"throw_statement" | b"exit_statement" => true,
        b"compound_statement" => {
            stmt.named_children().last().is_some_and(is_terminator)
        }
        b"expression_statement" => stmt.named_children().any(|child| {
            matches!(
                child.kind().to_bytes(),
                b"throw_expression" | b"exit_statement"
            )
        }),
        _ => false,
    }
}

struct Narrowing {
    ctx: *mut PhpContext,
    arena: *mut Arena,
}

impl Narrowing {
    fn text(&self, node: Node<'_>) -> Option<&CStr> {
        let text = unsafe { cbm_php_node_text(self.ctx, node.as_raw()) };
        (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
    }

    fn variable(&self, node: Node<'_>) -> Option<*const c_char> {
        if node.kind() != c"variable_name" {
            return None;
        }
        let name = unsafe { variable_name(self.ctx, node) };
        (!name.is_null()).then_some(name)
    }

    fn bind_class(
        &self,
        var: *const c_char,
        class: *const c_char,
    ) -> Option<Binding> {
        let class = unsafe { php_resolve_class_name(self.ctx, class) };
        (!class.is_null()).then(|| Binding {
            name: unsafe { cbm_arena_strdup(self.arena, var) },
            ty: unsafe { cbm_type_named(self.arena.cast(), class) },
        })
    }

    fn is_a(&self, call: Node<'_>) -> Option<Binding> {
        let mut args = arguments(call);
        let variable = args.next()?;
        let class = args.next()?;
        let variable = self.variable(variable)?;
        let raw =
            unsafe { cbm_php_node_text(self.ctx, class.as_raw()) }.cast_mut();
        if raw.is_null() {
            return None;
        }
        let text = unsafe { CStr::from_ptr(raw) }.to_bytes();
        let size = text.len();
        let class = if size >= 8 && text.ends_with(b"::class") {
            // The parser bridge copied the token into the writable file arena.
            unsafe { raw.add(size - 7).write(0) };
            raw
        } else if size >= 2 && matches!(text[0], b'\'' | b'"') {
            unsafe {
                raw.add(size - 1).write(0);
                raw.add(1)
            }
        } else {
            raw
        };
        self.bind_class(variable, class)
    }

    fn builtin(&self, call: Node<'_>, builtin: &CStr) -> Option<Binding> {
        let arg = call.field(c"arguments")?.named_children().next()?;
        let var = if arg.kind() == c"argument" {
            arg.named_children()
                .find(|child| child.kind() == c"variable_name")?
        } else {
            arg
        };
        let name = self.variable(var)?;
        Some(Binding {
            name: unsafe { cbm_arena_strdup(self.arena, name) },
            ty: unsafe { cbm_type_builtin(self.arena.cast(), builtin.as_ptr()) },
        })
    }

    fn single_predicate(&self, cond: Node<'_>) -> Option<Binding> {
        match cond.kind().to_bytes() {
            b"binary_expression" => {
                let left = cond.field(c"left")?;
                let right = cond.field(c"right")?;
                if self.text(cond.field(c"operator")?)? != c"instanceof" {
                    return None;
                }
                let name = self.variable(left)?;
                self.bind_class(name, self.text(right)?.as_ptr())
            }
            b"function_call_expression" => {
                let name = self.text(cond.field(c"function")?)?;
                if name == c"is_a" {
                    self.is_a(cond)
                } else {
                    self.builtin(cond, predicate_builtin(name)?)
                }
            }
            _ => None,
        }
    }

    fn collect(
        &self,
        cond: Option<Node<'_>>,
        bindings: &mut [Option<Binding>],
    ) -> usize {
        let (Some(cond), false) = (cond, bindings.is_empty()) else {
            return 0;
        };
        if cond.kind() == c"parenthesized_expression" {
            return self.collect(cond.named_children().next(), bindings);
        }
        if cond.kind() == c"binary_expression"
            && cond
                .field(c"operator")
                .and_then(|op| self.text(op))
                .is_some_and(|op| op == c"&&" || op == c"and")
        {
            let left = self.collect(cond.field(c"left"), bindings);
            return left
                + self.collect(cond.field(c"right"), &mut bindings[left..]);
        }
        if let Some(binding) = self.single_predicate(cond) {
            bindings[0] = Some(binding);
            return 1;
        }
        0
    }

    fn first(&self, condition: Option<Node<'_>>) -> Option<Binding> {
        let mut one = [None];
        self.collect(condition, &mut one);
        one[0]
    }

    fn negated(&self, mut condition: Node<'_>) -> Option<Binding> {
        for _ in 0..4 {
            if condition.kind() != c"parenthesized_expression" {
                break;
            }
            condition = condition.named_children().next()?;
        }
        if condition.kind() != c"unary_op_expression"
            || self.text(condition.field(c"operator")?)? != c"!"
        {
            return None;
        }
        let operand = condition.field(c"operand").or_else(|| {
            condition
                .named_children()
                .find(|child| child.kind() != c"unary_op_expression")
        });
        self.first(operand)
    }

    fn visit(&self, node: Node<'_>) {
        unsafe { cbm_php_visit_file_statement(self.ctx, node.as_raw()) };
    }

    fn visit_narrowed(&self, body: Node<'_>, bindings: &[Option<Binding>]) {
        if bindings.is_empty() {
            self.visit(body);
            return;
        }
        let previous = unsafe { cbm_php_scope_view(self.ctx) }.scope;
        let scope = unsafe { cbm_scope_push(self.arena, previous) };
        unsafe { cbm_php_swap_scope(self.ctx, scope) };
        for &binding in bindings.iter().flatten() {
            binding.apply(scope);
        }
        self.visit(body);
        unsafe { cbm_php_swap_scope(self.ctx, previous) };
    }

    fn conditional(&self, statement: Node<'_>) {
        let condition = statement
            .named_children()
            .find(|node| node.kind() == c"parenthesized_expression");
        let mut bindings = [None; 8];
        let count = self.collect(condition, &mut bindings);
        let guard = condition.and_then(|node| self.negated(node));

        let mut past_condition = false;
        let mut walked_body = false;
        let mut terminates = false;
        for child in statement.named_children() {
            if !past_condition {
                past_condition = child.kind() == c"parenthesized_expression";
                self.visit(child);
            } else if !walked_body {
                walked_body = true;
                terminates = is_terminator(child);
                self.visit_narrowed(child, &bindings[..count]);
            } else {
                self.visit(child);
            }
        }
        if terminates && let Some(binding) = guard {
            binding.apply(unsafe { cbm_php_scope_view(self.ctx) }.scope);
        }
    }

    fn assert(&self, call: Node<'_>) {
        let Some(function) = call.field(c"function") else {
            return;
        };
        if self.text(function) == Some(c"assert")
            && let Some(binding) = self.first(arguments(call).next())
        {
            binding.apply(unsafe { cbm_php_scope_view(self.ctx) }.scope);
        }
    }
}

/// # Safety
/// The native PHP context and the parsed statement stay live through the walk.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_if_narrowing(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    if !node.is_null() {
        let arena = unsafe { cbm_php_scope_view(ctx) }.arena;
        Narrowing { ctx, arena }.conditional(unsafe { Node::from_root(node) });
    }
}

/// # Safety
/// The native PHP context and the parsed call stay live through the walk.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_assert_narrowing(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    if !node.is_null() {
        let arena = unsafe { cbm_php_scope_view(ctx) }.arena;
        Narrowing { ctx, arena }.assert(unsafe { Node::from_root(node) });
    }
}
