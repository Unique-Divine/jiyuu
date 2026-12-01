//! Collect declared, promoted, and constructor-inferred PHP property types.

use std::ffi::{CStr, c_char};

use crate::go_eval::native::{Type, TypeView, view_type};
use crate::native_tree::{BorrowedNode as Node, RawNode, TreeCursor};
use crate::native_type_registry::Arena;
use crate::php_field_storage::{Fields, add_field};
use crate::php_names::cbm_php_scope_view;
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_scopes::variable_name;
use crate::php_type_node::cbm_php_parse_type_node;

unsafe extern "C" {
    fn cbm_arena_strdup(arena: *mut Arena, name: *const c_char) -> *mut c_char;
}

#[derive(Clone, Copy)]
struct Parameter {
    name: *const c_char,
    ty: Type,
}

fn parameter_name(node: Node<'_>) -> Option<Node<'_>> {
    node.field(c"name").or_else(|| {
        node.children()
            .find(|child| child.kind() == c"variable_name")
    })
}

struct Properties {
    ctx: *mut PhpContext,
    arena: *mut Arena,
    fields: *mut Fields,
}

impl Properties {
    fn add(&self, name: *const c_char, ty: Type) {
        unsafe { add_field(self.fields, self.arena, name, ty) };
    }

    fn parse_type(&self, node: Node<'_>) -> Option<Type> {
        let ty = unsafe {
            cbm_php_parse_type_node(self.ctx, self.arena.cast(), node.as_raw())
        };
        (!matches!(unsafe { view_type(ty) }, TypeView::Unknown)).then_some(ty)
    }

    fn property_type(&self, node: Node<'_>) -> Option<Type> {
        node.field(c"type")
            .and_then(|ty| self.parse_type(ty))
            .or_else(|| {
                let hint = node.named_children().find(|child| {
                    matches!(
                        child.kind().to_bytes(),
                        b"named_type"
                            | b"primitive_type"
                            | b"union_type"
                            | b"intersection_type"
                            | b"optional_type"
                    )
                })?;
                self.parse_type(hint)
            })
    }

    fn declared(&self, node: Node<'_>) {
        let Some(ty) = self.property_type(node) else {
            return;
        };
        for child in node.named_children() {
            if child.kind() == c"property_element" {
                for variable in child
                    .named_children()
                    .filter(|n| n.kind() == c"variable_name")
                {
                    let name = unsafe { variable_name(self.ctx, variable) };
                    if !name.is_null() {
                        self.add(name, ty);
                        break;
                    }
                }
            } else if child.kind() == c"variable_name" {
                let name = unsafe { variable_name(self.ctx, child) };
                self.add(name, ty);
            }
        }
    }

    fn promoted(&self, node: Node<'_>) {
        if let (Some(ty), Some(variable)) =
            (self.property_type(node), parameter_name(node))
        {
            self.add(unsafe { variable_name(self.ctx, variable) }, ty);
        }
    }

    fn parameter(&self, node: Node<'_>) -> Option<Parameter> {
        if !matches!(
            node.kind().to_bytes(),
            b"simple_parameter" | b"property_promotion_parameter"
        ) {
            return None;
        }
        let ty = self.parse_type(node.field(c"type")?)?;
        let node = parameter_name(node)?;
        let name = unsafe { variable_name(self.ctx, node) };
        (!name.is_null()).then(|| Parameter {
            name: unsafe { cbm_arena_strdup(self.arena, name) },
            ty,
        })
    }

    fn assignment(&self, node: Node<'_>, params: &[Option<Parameter>]) {
        let (Some(left), Some(right)) =
            (node.field(c"left"), node.field(c"right"))
        else {
            return;
        };
        if left.kind() != c"member_access_expression"
            || right.kind() != c"variable_name"
        {
            return;
        }
        let (Some(object), Some(field)) =
            (left.field(c"object"), left.field(c"name"))
        else {
            return;
        };
        let object = unsafe { cbm_php_node_text(self.ctx, object.as_raw()) };
        let field = unsafe { cbm_php_node_text(self.ctx, field.as_raw()) };
        let source = unsafe { variable_name(self.ctx, right) };
        if object.is_null()
            || field.is_null()
            || source.is_null()
            || unsafe { CStr::from_ptr(object) } != c"$this"
        {
            return;
        }
        let source = unsafe { CStr::from_ptr(source) };
        for param in params.iter().flatten() {
            if !param.name.is_null()
                && unsafe { CStr::from_ptr(param.name) } == source
            {
                self.add(field, param.ty);
                break;
            }
        }
    }

    fn constructor(&self, method: Node<'_>) {
        let Some(parameters) = method.field(c"parameters") else {
            return;
        };
        let mut params = [None; 32];
        let mut count = 0;
        for param in parameters
            .named_children()
            .filter_map(|node| self.parameter(node))
            .take(32)
        {
            params[count] = Some(param);
            count += 1;
        }
        let Some(body) = method.field(c"body").filter(|_| count != 0) else {
            return;
        };

        // The existing bounded LIFO walk gives the last assignment first
        // chance to bind a field that has no explicit declaration.
        let mut stack = [None; 64];
        stack[0] = Some(body);
        let mut top = 1;
        // The stack and cursor borrow the same live constructor tree.
        let mut cursor = unsafe { TreeCursor::new(*body.as_raw()) };
        while top != 0 {
            top -= 1;
            let Some(node) = stack[top].take() else {
                continue;
            };
            if node.kind() == c"assignment_expression" {
                self.assignment(node, &params[..count]);
            }
            for child in unsafe { node.children_with(&mut cursor) }
                .take(stack.len() - top)
            {
                stack[top] = Some(child);
                top += 1;
            }
        }
    }
}

/// # Safety
/// The context, field table, and parsed node stay live through extraction.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_collect_property_types(
    ctx: *mut PhpContext,
    node: &RawNode,
    fields: *mut Fields,
) {
    if node.is_null() {
        return;
    }
    let arena = unsafe { cbm_php_scope_view(ctx) }.arena;
    let properties = Properties { ctx, arena, fields };
    let node = unsafe { Node::from_root(node) };
    match node.kind().to_bytes() {
        b"property_declaration" => properties.declared(node),
        b"property_promotion_parameter" => properties.promoted(node),
        b"method_declaration" => properties.constructor(node),
        _ => {}
    }
}
