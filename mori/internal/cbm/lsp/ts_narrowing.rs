//! Branch-local narrowing used by the TypeScript resolver.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;

use crate::go_eval::native::{Type, cbm_type_builtin};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    RegisteredType, TypeRegistry, cbm_registry_lookup_type,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_member_lookup::{Fields, matching_rows};
use crate::ts_relater::{NAMED, UNION, ViewType};
use crate::ts_symbols::{Scope, cbm_scope_lookup};

const LITERAL: u32 = 22;

#[repr(C)]
#[derive(Clone, Copy)]
struct Context {
    native: *mut c_void,
    arena: *mut c_void,
    source: *const c_char,
    scope: *const Scope,
    registry: *const TypeRegistry,
    view_type: ViewType,
    fields: unsafe extern "C" fn(*const RegisteredType) -> Fields,
    parse_class: unsafe extern "C" fn(*mut c_void, *const c_char) -> Type,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Narrowing {
    name: *const c_char,
    ty: Type,
    inverted: bool,
}

impl Narrowing {
    const NONE: Self = Self {
        name: null(),
        ty: null(),
        inverted: false,
    };
}

fn unquote(text: &[u8]) -> Option<&[u8]> {
    let first = *text.first()?;
    if matches!(first, b'\'' | b'"')
        && text.len() >= 2
        && text.last() == Some(&first)
    {
        return Some(&text[1..text.len() - 1]);
    }
    None
}

impl Context {
    unsafe fn text(&self, node: RawNode) -> *mut c_char {
        // SAFETY: C lends a source buffer covering this tree.
        unsafe { cbm_node_text(self.arena, node, self.source) }
    }

    unsafe fn binary(
        &self,
        node: RawNode,
    ) -> Option<(*const c_char, RawNode, RawNode)> {
        // SAFETY: C lends the condition node's live tree.
        unsafe {
            let node = strip_parens(node)?;
            if !node.is(c"binary_expression") {
                return None;
            }
            let op = self.text(node.field(c"operator")?);
            if op.is_null() {
                return None;
            }
            Some((op, node.field(c"left")?, node.field(c"right")?))
        }
    }

    unsafe fn builtin(&self, text: *mut c_char) -> Type {
        // SAFETY: The caller lends text from the arena, and the constructor copies it.
        unsafe {
            if text.is_null() {
                return null();
            }
            let quoted = CStr::from_ptr(text).to_bytes();
            let name = if unquote(quoted).is_some() {
                let closing_quote = quoted.len() - 1;
                // This token is a fresh arena copy. End it at the closing
                // quote and pass the bytes after the opening quote.
                text.add(closing_quote).write(0);
                text.add(1).cast_const()
            } else {
                text.cast_const()
            };
            cbm_type_builtin(self.arena, name)
        }
    }

    unsafe fn ordinary(
        &self,
        op: &CStr,
        left: RawNode,
        right: RawNode,
    ) -> Narrowing {
        // SAFETY: The operator and both operands belong to the live resolver.
        unsafe {
            if op == c"instanceof"
                && left.is(c"identifier")
                && right.is(c"identifier")
            {
                let name = self.text(left);
                let class = self.text(right);
                let ty = if class.is_null() {
                    null()
                } else {
                    (self.parse_class)(self.native, class)
                };
                return Narrowing {
                    name,
                    ty,
                    inverted: false,
                };
            }
            let inverted = match op.to_bytes() {
                b"!=" | b"!==" => true,
                b"==" | b"===" => false,
                _ => return Narrowing::NONE,
            };
            if !left.is(c"unary_expression") {
                return Narrowing::NONE;
            }
            let Some(unary_op) = left.field(c"operator") else {
                return Narrowing::NONE;
            };
            let unary_op = self.text(unary_op);
            let Some(argument) = left.field(c"argument") else {
                return Narrowing::NONE;
            };
            if unary_op.is_null()
                || CStr::from_ptr(unary_op) != c"typeof"
                || !argument.is(c"identifier")
                || !right.is(c"string")
            {
                return Narrowing::NONE;
            }
            Narrowing {
                name: self.text(argument),
                ty: self.builtin(self.text(right)),
                inverted,
            }
        }
    }

    unsafe fn discriminated(
        &self,
        op: &CStr,
        left: RawNode,
        right: RawNode,
    ) -> Narrowing {
        // SAFETY: The operands, scope, registry, and registered type views are live.
        unsafe {
            if !matches!(op.to_bytes(), b"==" | b"===")
                || !left.is(c"member_expression")
                || !right.is(c"string")
            {
                return Narrowing::NONE;
            }
            let (Some(object), Some(property)) =
                (left.field(c"object"), left.field(c"property"))
            else {
                return Narrowing::NONE;
            };
            if !object.is(c"identifier") {
                return Narrowing::NONE;
            }
            let (name, property, literal) =
                (self.text(object), self.text(property), self.text(right));
            if name.is_null() || property.is_null() || literal.is_null() {
                return Narrowing::NONE;
            }
            let property = CStr::from_ptr(property);
            let literal = CStr::from_ptr(literal).to_bytes();
            let literal = unquote(literal).unwrap_or(literal);
            let union = cbm_scope_lookup(self.scope, name);
            let ty = self.union_member(union, property, literal);
            if ty.is_null() {
                Narrowing::NONE
            } else {
                Narrowing {
                    name,
                    ty,
                    inverted: false,
                }
            }
        }
    }
}

/// # Safety
/// The context lends the source, tree, scope, and arena through this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_narrow_condition(
    ctx: &Context,
    condition: RawNode,
    discriminated: bool,
) -> Narrowing {
    // SAFETY: The caller provides live resolver inputs for both operand views.
    unsafe {
        let Some((op, left, right)) = ctx.binary(condition) else {
            return Narrowing::NONE;
        };
        let op = CStr::from_ptr(op);
        if discriminated {
            ctx.discriminated(op, left, right)
        } else {
            ctx.ordinary(op, left, right)
        }
    }
}

type Native = *mut c_void;
type LexicalScope = *mut Scope;

#[repr(C)]
struct FlowOperations {
    process: unsafe extern "C" fn(Native, RawNode),
    current_scope: unsafe extern "C" fn(Native) -> LexicalScope,
    push_binding: unsafe extern "C" fn(Native, *const c_char, Type),
    restore_scope: unsafe extern "C" fn(Native, LexicalScope),
}

struct Flow<'a> {
    types: &'a Context,
    ops: &'a FlowOperations,
}

unsafe fn strip_parens(mut node: RawNode) -> Option<RawNode> {
    // SAFETY: C lends the tree for the entire branch walk.
    unsafe {
        while !node.is_null() && node.is(c"parenthesized_expression") {
            node = node.named_children().next()?;
        }
    }
    (!node.is_null()).then_some(node)
}

impl Context {
    unsafe fn union_member(
        &self,
        union: Type,
        property: &CStr,
        literal: &[u8],
    ) -> Type {
        // SAFETY: The union, its members, and registry fields remain live in the resolver.
        unsafe {
            let view = (self.view_type)(union);
            if view.kind != UNION || view.children.is_null() {
                return null();
            }
            for &member in view.children() {
                let view = (self.view_type)(member);
                if view.kind != NAMED {
                    continue;
                }
                let row = cbm_registry_lookup_type(self.registry, view.name);
                if row.is_null() {
                    continue;
                }
                let fields = (self.fields)(row);
                if matching_rows(fields.names, fields.types, property).any(
                    |field| {
                        let shape = (self.view_type)(field);
                        match shape.kind {
                            LITERAL => shape.value().is_some_and(|value| {
                                value.to_bytes() == literal
                            }),
                            NAMED => {
                                shape
                                    .name()
                                    .and_then(|name| unquote(name.to_bytes()))
                                    == Some(literal)
                            }
                            _ => false,
                        }
                    },
                ) {
                    return member;
                }
            }
            null()
        }
    }
}

impl Flow<'_> {
    unsafe fn process(&self, node: RawNode) {
        // SAFETY: The resolver and tree remain live across this recursive walk.
        unsafe { (self.ops.process)(self.types.native, node) };
    }

    unsafe fn if_branch(&self, statement: RawNode) {
        // SAFETY: The caller lends the whole statement and its native resolver.
        unsafe {
            let condition = statement.field(c"condition");
            let consequence = statement.field(c"consequence");
            let alternative = statement.field(c"alternative");
            let mut narrow = Narrowing::NONE;
            if let Some(condition) = condition {
                self.process(condition);
                let scope = (self.ops.current_scope)(self.types.native);
                let current = Context {
                    scope: scope.cast_const(),
                    ..*self.types
                };
                narrow =
                    cbm_rust_ts_narrow_condition(&current, condition, false);
                if narrow.name.is_null() || narrow.ty.is_null() {
                    narrow =
                        cbm_rust_ts_narrow_condition(&current, condition, true);
                }
            }
            for (node, inverted) in [(consequence, false), (alternative, true)] {
                let Some(node) = node else {
                    continue;
                };
                if !narrow.name.is_null()
                    && !narrow.ty.is_null()
                    && narrow.inverted == inverted
                {
                    let saved = (self.ops.current_scope)(self.types.native);
                    (self.ops.push_binding)(
                        self.types.native,
                        narrow.name,
                        narrow.ty,
                    );
                    self.process(node);
                    (self.ops.restore_scope)(self.types.native, saved);
                } else {
                    self.process(node);
                }
            }
        }
    }

    unsafe fn switch_discriminant(
        &self,
        value: RawNode,
    ) -> Option<(*const c_char, *const c_char, Type)> {
        // SAFETY: The expression and lexical bindings stay live in the resolver.
        unsafe {
            let value = strip_parens(value)?;
            if !value.is(c"member_expression") {
                return None;
            }
            let object = value.field(c"object")?;
            let property = value.field(c"property")?;
            if !object.is(c"identifier") {
                return None;
            }
            let name = self.types.text(object);
            let property = self.types.text(property);
            if name.is_null() || property.is_null() {
                return None;
            }
            let scope = (self.ops.current_scope)(self.types.native);
            let type_ = cbm_scope_lookup(scope.cast_const(), name);
            let shape = (self.types.view_type)(type_);
            (shape.kind == UNION).then_some((name, property, type_))
        }
    }

    unsafe fn case_member(
        &self,
        case_node: RawNode,
        discriminant: (*const c_char, *const c_char, Type),
    ) -> Type {
        // SAFETY: The case value and its discriminant belong to the active tree and scope.
        unsafe {
            let Some(value) = case_node.field(c"value") else {
                return null();
            };
            if !value.is(c"string") {
                return null();
            }
            let literal = self.types.text(value);
            if literal.is_null() {
                return null();
            }
            let literal = CStr::from_ptr(literal).to_bytes();
            self.types.union_member(
                discriminant.2,
                CStr::from_ptr(discriminant.1),
                unquote(literal).unwrap_or(literal),
            )
        }
    }

    unsafe fn switch_branches(&self, statement: RawNode) {
        // SAFETY: C lends the statement tree and current lexical scope.
        unsafe {
            let value = statement.field(c"value");
            let body = statement.field(c"body");
            if let Some(value) = value {
                self.process(value);
            }
            let discriminant =
                value.and_then(|value| self.switch_discriminant(value));
            let Some(body) = body else {
                return;
            };
            for case_node in body.named_children() {
                let is_case = case_node.is(c"switch_case");
                if !is_case && !case_node.is(c"switch_default") {
                    self.process(case_node);
                    continue;
                }
                let narrowed = if is_case {
                    discriminant
                        .map_or(null(), |info| self.case_member(case_node, info))
                } else {
                    null()
                };
                let saved = (self.ops.current_scope)(self.types.native);
                if let Some((name, _, _)) = discriminant
                    && !narrowed.is_null()
                {
                    (self.ops.push_binding)(self.types.native, name, narrowed);
                }
                for child in case_node.children() {
                    self.process(child);
                }
                (self.ops.restore_scope)(self.types.native, saved);
            }
        }
    }
}

/// # Safety
/// C lends the live resolver inputs, statement, and reentrant resolver operations.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_process_flow(
    context: &Context,
    statement: RawNode,
    ops: &FlowOperations,
    switch: bool,
) {
    let flow = Flow {
        types: context,
        ops,
    };
    // SAFETY: The resolver retains the syntax tree and source during callbacks.
    unsafe {
        if switch {
            flow.switch_branches(statement);
        } else {
            flow.if_branch(statement);
        }
    }
}
