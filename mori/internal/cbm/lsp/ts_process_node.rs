//! TypeScript syntax walks that drive scope and call resolution.

use std::ffi::{c_char, c_void};
use std::ptr::null;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::RawNode;
use crate::node_helpers::cbm_node_text;
use crate::ts_relater::{FUNC, ViewType, terminated};

type Native = *mut c_void;
type Scope = *mut c_void;

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

#[repr(C)]
struct Input {
    native: Native,
    arena: *mut c_void,
    source: *const c_char,
    jsx: bool,
}

#[repr(C)]
struct Operations {
    push_scope: unsafe extern "C" fn(Native) -> Scope,
    restore_scope: unsafe extern "C" fn(Native, Scope),
    current_module: unsafe extern "C" fn(Native) -> *const c_char,
    set_module: unsafe extern "C" fn(Native, *const c_char),
    join: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    process_statement: unsafe extern "C" fn(Native, RawNode),
    resolve_call: unsafe extern "C" fn(Native, RawNode, bool),
    signature_for_call: unsafe extern "C" fn(Native, RawNode, RawNode) -> Type,
    view_type: ViewType,
    process_callback: Option<unsafe extern "C" fn(Native, RawNode, Type)>,
    resolve_jsx: unsafe extern "C" fn(Native, RawNode),
    process_flow: unsafe extern "C" fn(Native, RawNode, bool),
    bind_parameter: unsafe extern "C" fn(Native, RawNode),
    process_function:
        unsafe extern "C" fn(Native, RawNode, *const c_char, *const c_char),
    parse_type: unsafe extern "C" fn(Native, RawNode) -> Type,
    bind: unsafe extern "C" fn(Native, *const c_char, Type),
}

struct Context<'a> {
    input: &'a Input,
    ops: &'a Operations,
}

impl Context<'_> {
    unsafe fn text(&self, node: RawNode) -> *const c_char {
        // SAFETY: The caller lends the tree and its live source buffer and arena.
        unsafe { cbm_node_text(self.input.arena, node, self.input.source) }
    }

    unsafe fn qualify(
        &self,
        owner: *const c_char,
        node: RawNode,
    ) -> Option<*const c_char> {
        // SAFETY: Both strings borrow the same live resolver state.
        unsafe {
            let name = self.text(node.field(c"name")?);
            (!name.is_null())
                .then(|| (self.ops.join)(self.input.arena, owner, name))
        }
    }

    unsafe fn call(&self, node: RawNode) -> bool {
        // SAFETY: The call, its operands and all callbacks borrow live resolver state.
        unsafe {
            let native = self.input.native;
            (self.ops.resolve_call)(native, node, false);
            (self.ops.resolve_call)(native, node, true);
            let (Some(function), Some(args)) =
                (node.field(c"function"), node.field(c"arguments"))
            else {
                return false;
            };
            let signature =
                (self.ops.signature_for_call)(native, function, args);
            let shape = (self.ops.view_type)(signature);
            if shape.kind != FUNC || shape.children.is_null() {
                return false;
            }
            self.process(function);
            let mut expected = terminated(shape.children);
            for arg in args.named_children() {
                let ty = expected.next().unwrap_or(null());
                if (arg.is(c"arrow_function") || arg.is(c"function_expression"))
                    && !ty.is_null()
                {
                    let shape = (self.ops.view_type)(ty);
                    if shape.kind == FUNC {
                        if let Some(legacy) = self.ops.process_callback {
                            legacy(native, arg, ty);
                        } else {
                            self.callback(arg, shape.children);
                        }
                        continue;
                    }
                }
                self.process(arg);
            }
            true
        }
    }

    unsafe fn callback(&self, node: RawNode, expected: *const Type) {
        // SAFETY: The callback AST and parameter types live for the scoped walk.
        unsafe {
            let native = self.input.native;
            let saved = (self.ops.push_scope)(native);
            let mut expected = terminated(expected);
            if let Some(param) = node.field(c"parameter") {
                if param.is(c"identifier") {
                    let name = self.text(param);
                    if !name.is_null() {
                        let ty = expected
                            .next()
                            .unwrap_or_else(|| cbm_type_unknown());
                        (self.ops.bind)(native, name, ty);
                    }
                }
            } else if let Some(params) = node.field(c"parameters") {
                for param in params.named_children() {
                    let mut ty = expected.next();
                    let name = if param.is(c"identifier") {
                        self.text(param)
                    } else {
                        let name = param
                            .field(c"pattern")
                            .or_else(|| param.field(c"name"))
                            .filter(|name| name.is(c"identifier"))
                            .map_or(null(), |name| self.text(name));
                        if let Some(annotation) = param.field(c"type") {
                            let ty_node = if annotation.is(c"type_annotation") {
                                annotation.named_children().next()
                            } else {
                                Some(annotation)
                            };
                            if let Some(ty_node) = ty_node {
                                let annotated =
                                    (self.ops.parse_type)(native, ty_node);
                                if !cbm_type_is_unknown(annotated) {
                                    ty = Some(annotated);
                                }
                            }
                        }
                        name
                    };
                    if !name.is_null() {
                        let ty = ty.unwrap_or_else(|| cbm_type_unknown());
                        (self.ops.bind)(native, name, ty);
                    }
                }
            }
            if let Some(body) = node.field(c"body") {
                if body.is(c"statement_block") {
                    for child in body.children() {
                        self.process(child);
                    }
                } else {
                    self.process(body);
                }
            }
            (self.ops.restore_scope)(native, saved);
        }
    }

    unsafe fn namespace_member(&self, node: RawNode) {
        // SAFETY: Namespace declarations and the resolved module belong to this file.
        unsafe {
            if node.is_null() {
                return;
            }
            if node.is(c"export_statement") {
                for child in node.named_children() {
                    self.namespace_member(child);
                }
                return;
            }
            let module = (self.ops.current_module)(self.input.native);
            if node.is(c"function_declaration")
                && !module.is_null()
                && let Some(name) = self.qualify(module, node)
            {
                (self.ops.process_function)(
                    self.input.native,
                    node,
                    name,
                    null(),
                );
                return;
            }
            self.process(node);
        }
    }

    unsafe fn namespace(&self, node: RawNode) {
        // SAFETY: The caller lends a mutable resolver and the whole namespace AST.
        unsafe {
            let native = self.input.native;
            let saved = (self.ops.current_module)(native);
            if !saved.is_null()
                && let Some(name) = node.field(c"name")
            {
                let name = self.text(name);
                if !name.is_null() && *name != 0 {
                    let module = (self.ops.join)(self.input.arena, saved, name);
                    (self.ops.set_module)(native, module);
                }
            }
            if let Some(body) = node.field(c"body") {
                for child in body.named_children() {
                    self.namespace_member(child);
                }
            }
            (self.ops.set_module)(native, saved);
        }
    }

    unsafe fn class(&self, node: RawNode) {
        // SAFETY: Method names and nodes borrow the live class declaration.
        unsafe {
            let native = self.input.native;
            let module = (self.ops.current_module)(native);
            if module.is_null() {
                return;
            }
            let Some(owner) =
                self.qualify(module, node).filter(|owner| !owner.is_null())
            else {
                return;
            };
            if let Some(body) = node.field(c"body") {
                for method in
                    body.named_children().filter(|m| m.is(c"method_definition"))
                {
                    if let Some(name) = self.qualify(owner, method) {
                        (self.ops.process_function)(native, method, name, owner);
                    }
                }
            }
        }
    }

    unsafe fn nested_function(&self, node: RawNode) {
        // SAFETY: The original lexical scope remains live through nested binding.
        unsafe {
            let native = self.input.native;
            let saved = (self.ops.push_scope)(native);
            if let Some(params) = node.field(c"parameters") {
                for param in params.named_children() {
                    (self.ops.bind_parameter)(native, param);
                }
            }
            if let Some(body) = node.field(c"body") {
                self.process(body);
            }
            (self.ops.restore_scope)(native, saved);
        }
    }

    unsafe fn process(&self, node: RawNode) {
        if node.is_null() {
            return;
        }
        // SAFETY: The recursive walk borrows live tree nodes and reentrant C operations.
        unsafe {
            let native = self.input.native;
            if node.is(c"statement_block") {
                let saved = (self.ops.push_scope)(native);
                for child in node.children() {
                    self.process(child);
                }
                (self.ops.restore_scope)(native, saved);
                return;
            }
            (self.ops.process_statement)(native, node);
            if node.is(c"call_expression") && self.call(node) {
                return;
            }
            if self.input.jsx
                && (node.is(c"jsx_element")
                    || node.is(c"jsx_self_closing_element"))
            {
                (self.ops.resolve_jsx)(native, node);
            }
            if node.is(c"switch_statement") {
                (self.ops.process_flow)(native, node, true);
            } else if node.is(c"if_statement") {
                (self.ops.process_flow)(native, node, false);
            } else if node.is(c"function_declaration")
                || node.is(c"method_definition")
                || node.is(c"function_expression")
                || node.is(c"arrow_function")
                || node.is(c"method_signature")
            {
                self.nested_function(node);
            } else if node.is(c"internal_module") {
                self.namespace(node);
            } else if node.is(c"class_declaration") {
                self.class(node);
            } else {
                for child in node.children() {
                    self.process(child);
                }
            }
        }
    }
}

/// # Safety
/// C lends the active resolver and a live syntax tree. The callbacks may recurse
/// and retain their original arena-backed context.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_process_node(
    input: &Input,
    node: RawNode,
    ops: &Operations,
) {
    // SAFETY: The input and operations belong to the active native resolver.
    unsafe { Context { input, ops }.process(node) };
}
