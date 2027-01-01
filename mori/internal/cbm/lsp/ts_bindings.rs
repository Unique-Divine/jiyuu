//! Variables, parameters, and destructuring in TypeScript lexical scopes.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::node_helpers::cbm_node_text;
use crate::require_names;
use crate::ts_expression::cbm_type_object_lit;
use crate::ts_relater::{Shape, TEMPLATE, TUPLE, ViewType};
use crate::ts_type_text::ffi::mark_written;

type Native = *mut c_void;

unsafe extern "C" {
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

#[repr(C)]
struct Operations {
    view_type: ViewType,
    evaluate: unsafe extern "C" fn(Native, RawNode) -> Type,
    parse_type: unsafe extern "C" fn(Native, RawNode) -> Type,
    member: unsafe extern "C" fn(Native, Type, *const c_char) -> Type,
    /// The exported name that the file's import gives a renamed name, or NULL.
    exported: unsafe extern "C" fn(Native, *const c_char) -> *const c_char,
}

#[repr(C)]
struct Input {
    native: Native,
    arena: *mut c_void,
    source: *const c_char,
    scope: *mut c_void,
}

struct Bindings<'a> {
    input: &'a Input,
    ops: &'a Operations,
}

fn template_element(shape: &Shape) -> Option<Type> {
    if shape.kind == TEMPLATE && !shape.children.is_null() {
        shape.children().first().copied()
    } else {
        None
    }
}

impl Bindings<'_> {
    unsafe fn text(&self, node: RawNode) -> *const c_char {
        // SAFETY: The source buffer and arena belong to this tree.
        unsafe { cbm_node_text(self.input.arena, node, self.input.source) }
    }

    fn bind(&self, name: *const c_char, ty: Type) {
        if !name.is_null() {
            // SAFETY: C lends the lexical scope, arena name, and type.
            unsafe { cbm_scope_bind(self.input.scope, name, ty) };
        }
    }

    fn member(&self, type_: Type, key: *const c_char) -> Type {
        // SAFETY: The type and field name stay valid through native member lookup.
        unsafe { (self.ops.member)(self.input.native, type_, key) }
    }

    unsafe fn pattern(&self, node: RawNode, type_: Type, tuple_elements: bool) {
        // SAFETY: The pattern and its children belong to the live syntax tree.
        unsafe {
            if node.is(c"identifier") {
                self.bind(self.text(node), type_);
            } else if node.is(c"object_pattern") {
                for child in node.named_children() {
                    if child.is(c"shorthand_property_identifier_pattern") {
                        let name = self.text(child);
                        if !name.is_null() {
                            self.bind(name, self.member(type_, name));
                        }
                    } else if child.is(c"pair_pattern") {
                        let (Some(key), Some(value)) =
                            (child.field(c"key"), child.field(c"value"))
                        else {
                            continue;
                        };
                        if value.is(c"identifier") {
                            let (key, value) =
                                (self.text(key), self.text(value));
                            if !key.is_null() && !value.is_null() {
                                self.bind(value, self.member(type_, key));
                            }
                        }
                    }
                }
            } else if node.is(c"array_pattern") {
                let shape = (self.ops.view_type)(type_);
                let template = template_element(&shape);
                for (index, child) in node.named_children().enumerate() {
                    if !child.is(c"identifier") {
                        continue;
                    }
                    let name = self.text(child);
                    if !name.is_null() {
                        let element = if tuple_elements
                            && shape.kind == TUPLE
                            && !shape.children.is_null()
                        {
                            shape.children().get(index).copied()
                        } else {
                            template
                        };
                        self.bind(
                            name,
                            element.unwrap_or_else(|| cbm_type_unknown()),
                        );
                    }
                }
            }
        }
    }

    /// With `import { other as run } from './kit'`, `run` of
    /// `const { run } = await import('./kit')` is not that import.
    unsafe fn hide_other_import(&self, member: RawNode, local: RawNode) {
        // SAFETY: Both nodes belong to the source, and the names to the arena.
        unsafe {
            let (member, local) = (self.text(member), self.text(local));
            if member.is_null() || local.is_null() {
                return;
            }
            let exported = (self.ops.exported)(self.input.native, local);
            if !exported.is_null()
                && CStr::from_ptr(exported) != CStr::from_ptr(member)
            {
                self.bind(local, cbm_type_unknown());
            }
        }
    }

    unsafe fn declaration(&self, node: RawNode) {
        // SAFETY: The declarator and callback results remain live in the resolver.
        unsafe {
            let Some(name) = node.field(c"name") else {
                return;
            };
            // A name taken out of `require(…)` is an import, as after `import`.
            let source = std::slice::from_raw_parts(
                self.input.source.cast(),
                node.range().end,
            );
            let taken =
                require_names::names(BorrowedNode::from_root(&node), source);
            if !taken.is_empty() {
                for (member, local) in taken {
                    self.hide_other_import(*member.as_raw(), *local.as_raw());
                }
                return;
            }
            let declared = node
                .field(c"type")
                .and_then(|annotation| annotation.named_children().next())
                .map(|ty| (self.ops.parse_type)(self.input.native, ty));
            let inferred = node.field(c"value").map_or_else(
                || cbm_type_unknown(),
                |value| (self.ops.evaluate)(self.input.native, value),
            );
            let type_ = declared
                .filter(|&ty| !ty.is_null() && !cbm_type_is_unknown(ty))
                .unwrap_or(inferred);
            self.pattern(name, type_, true);
        }
    }

    unsafe fn annotation(&self, node: RawNode) -> Option<RawNode> {
        // SAFETY: The annotation and its children borrow the live tree.
        unsafe {
            if node.is(c"type_annotation") {
                node.named_children().next()
            } else {
                Some(node)
            }
        }
    }

    unsafe fn object_type(&self, node: RawNode) -> Type {
        let mut names = [null(); 32];
        let mut types = [null(); 32];
        let mut count = 0;
        // SAFETY: The property nodes and results borrow the live tree and arena.
        unsafe {
            for member in node.named_children() {
                if count == names.len() - 1 {
                    break;
                }
                if !member.is(c"property_signature") {
                    continue;
                }
                let Some(name) = member.field(c"name") else {
                    continue;
                };
                let name = self.text(name);
                if name.is_null() {
                    continue;
                }
                let type_ = member
                    .field(c"type")
                    .and_then(|annotation| self.annotation(annotation))
                    .map_or_else(
                        || cbm_type_unknown(),
                        |ty| (self.ops.parse_type)(self.input.native, ty),
                    );
                names[count] = name;
                types[count] = type_;
                count += 1;
            }
            mark_written(&names[..=count]);
            mark_written(&types[..=count]);
            cbm_type_object_lit(
                self.input.arena,
                names.as_ptr(),
                types.as_ptr(),
                null(),
                null(),
            )
        }
    }

    unsafe fn parameter(&self, node: RawNode) {
        // SAFETY: The parameter and callback results remain live in the resolver.
        unsafe {
            if !node.is(c"required_parameter")
                && !node.is(c"optional_parameter")
                && !node.is(c"tuple_parameter")
                && !node.is(c"optional_tuple_parameter")
            {
                return;
            }
            let pattern = node
                .field(c"pattern")
                .or_else(|| node.field(c"name"))
                .or_else(|| {
                    node.named_children().find(|child| {
                        !child.is(c"type_annotation") && !child.is(c"decorator")
                    })
                });
            let Some(pattern) = pattern else {
                return;
            };
            let annotation = node
                .field(c"type")
                .or_else(|| {
                    node.named_children()
                        .find(|child| child.is(c"type_annotation"))
                })
                .and_then(|annotation| self.annotation(annotation));
            let ty = annotation.map_or_else(
                || cbm_type_unknown(),
                |ty| {
                    if ty.is(c"object_type") {
                        self.object_type(ty)
                    } else {
                        (self.ops.parse_type)(self.input.native, ty)
                    }
                },
            );
            self.pattern(pattern, ty, false);
        }
    }

    unsafe fn loop_binding(&self, node: RawNode) {
        // SAFETY: The statement and callback results remain live in the resolver.
        unsafe {
            let (Some(left), Some(right)) =
                (node.field(c"left"), node.field(c"right"))
            else {
                return;
            };
            let iterable = (self.ops.evaluate)(self.input.native, right);
            let shape = (self.ops.view_type)(iterable);
            let element =
                template_element(&shape).unwrap_or_else(|| cbm_type_unknown());
            let binding = if left.is(c"variable_declaration")
                || left.is(c"lexical_declaration")
            {
                left.named_children().next().and_then(|decl| {
                    if decl.is(c"variable_declarator") {
                        decl.field(c"name")
                    } else {
                        None
                    }
                })
            } else {
                Some(left)
            };
            if let Some(name) = binding.filter(|name| name.is(c"identifier")) {
                self.bind(self.text(name), element);
            }
        }
    }

    unsafe fn statement(&self, node: RawNode) {
        // SAFETY: The caller lends a live syntax node or an empty node.
        unsafe {
            if node.is_null() {
                return;
            }
            if node.is(c"lexical_declaration")
                || node.is(c"variable_declaration")
            {
                for decl in node
                    .named_children()
                    .filter(|child| child.is(c"variable_declarator"))
                {
                    self.declaration(decl);
                }
            } else if node.is(c"for_in_statement")
                || node.is(c"for_of_statement")
            {
                self.loop_binding(node);
            }
        }
    }
}

/// # Safety
/// The caller lends the active TypeScript scope, tree, and resolver.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_bind_node(
    input: &Input,
    ops: &Operations,
    node: RawNode,
    parameter: bool,
) {
    let bindings = Bindings { input, ops };
    // SAFETY: The C caller keeps the input (including the scope) live.
    unsafe {
        if parameter {
            bindings.parameter(node);
        } else {
            bindings.statement(node);
        }
    }
}
