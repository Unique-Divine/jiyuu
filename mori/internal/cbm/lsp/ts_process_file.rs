//! File and routine boundaries for the TypeScript statement walk.

use std::ffi::{c_char, c_uint, c_void};
use std::ptr::null;
use std::slice;

use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    RegisteredFunc, TypeRegistry, cbm_registry_lookup_func,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_relater::terminated;

type Native = *mut c_void;
type Scope = *mut c_void;

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

#[repr(C)]
struct Frame {
    scope: Scope,
    function: *const c_char,
    class: *const c_char,
}

#[repr(C)]
struct SignatureParameters {
    names: *const *const c_char,
    types: *const Type,
}

#[repr(C)]
struct Operations {
    arena_children:
        unsafe extern "C" fn(*mut c_void, RawNode, *mut c_uint) -> *mut RawNode,
    module: unsafe extern "C" fn(Native) -> *const c_char,
    qualify: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    enter: unsafe extern "C" fn(Native, *const c_char, *const c_char) -> Frame,
    leave: unsafe extern "C" fn(Native, Frame),
    annotation: unsafe extern "C" fn(Native, RawNode),
    statement: unsafe extern "C" fn(Native, RawNode),
    process: unsafe extern "C" fn(Native, RawNode),
    bind: unsafe extern "C" fn(Native, *const c_char, Type),
    lookup: unsafe extern "C" fn(Native, *const c_char) -> Type,
    read_parameters:
        unsafe extern "C" fn(*const RegisteredFunc) -> SignatureParameters,
}

#[repr(C)]
struct Input {
    native: Native,
    arena: *mut c_void,
    source: *const c_char,
    registry: *const TypeRegistry,
}

struct Context<'a> {
    input: &'a Input,
    ops: &'a Operations,
}

fn declaration(node: RawNode) -> bool {
    // SAFETY: The caller supplies a node from the live file syntax tree.
    unsafe {
        node.is(c"lexical_declaration") || node.is(c"variable_declaration")
    }
}

impl Context<'_> {
    unsafe fn function_body(
        &self,
        function: RawNode,
        qn: *const c_char,
        owner: *const c_char,
    ) {
        if function.is_null() {
            return;
        }
        // SAFETY: The file and routine scopes remain live while processing the body.
        unsafe {
            let native = self.input.native;
            let frame = (self.ops.enter)(native, qn, owner);
            if !owner.is_null() {
                (self.ops.bind)(
                    native,
                    c"this".as_ptr(),
                    cbm_type_named(self.input.arena, owner),
                );
            }
            if let Some(params) = function.field(c"parameters") {
                for param in params.named_children() {
                    (self.ops.annotation)(native, param);
                }
                if !qn.is_null() {
                    let registered =
                        cbm_registry_lookup_func(self.input.registry, qn);
                    if !registered.is_null() {
                        let params = (self.ops.read_parameters)(registered);
                        for (name, ty) in terminated(params.names)
                            .zip(terminated(params.types))
                        {
                            if !cbm_type_is_unknown(ty) {
                                let current = (self.ops.lookup)(native, name);
                                if current.is_null()
                                    || cbm_type_is_unknown(current)
                                {
                                    (self.ops.bind)(native, name, ty);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(body) = function.field(c"body") {
                if body.is(c"statement_block") {
                    for child in body.children() {
                        (self.ops.process)(native, child);
                    }
                } else {
                    (self.ops.process)(native, body);
                }
            }
            (self.ops.leave)(native, frame);
        }
    }

    unsafe fn named_routine(
        &self,
        module: *const c_char,
        name_node: RawNode,
        function: RawNode,
    ) {
        // SAFETY: The name and routine borrow the current file's tree and arena.
        unsafe {
            let name =
                cbm_node_text(self.input.arena, name_node, self.input.source);
            if !name.is_null() {
                let qn = (self.ops.qualify)(self.input.arena, module, name);
                self.function_body(function, qn, null());
            }
        }
    }

    unsafe fn top_level_entry(&self, node: RawNode) {
        // SAFETY: The declaration and any nested names belong to the current file.
        unsafe {
            let native = self.input.native;
            if declaration(node) {
                let module = (self.ops.module)(native);
                if module.is_null() {
                    return;
                }
                for decl in node
                    .named_children()
                    .filter(|child| child.is(c"variable_declarator"))
                {
                    let (Some(name), Some(value)) =
                        (decl.field(c"name"), decl.field(c"value"))
                    else {
                        continue;
                    };
                    if name.is(c"identifier") && value.is(c"arrow_function") {
                        self.named_routine(module, name, value);
                    }
                }
            } else if node.is(c"function_declaration") {
                let module = (self.ops.module)(native);
                if !module.is_null()
                    && let Some(name) = node.field(c"name")
                {
                    self.named_routine(module, name, node);
                }
            } else if node.is(c"class_declaration")
                || node.is(c"internal_module")
            {
                (self.ops.process)(native, node);
            }
        }
    }

    unsafe fn file(&self, root: RawNode) {
        // SAFETY: The collected children remain live through both passes.
        unsafe {
            let mut count = 0;
            let nodes =
                (self.ops.arena_children)(self.input.arena, root, &mut count);
            if count == 0 {
                return;
            }
            let nodes = slice::from_raw_parts(nodes, count as usize);
            for &node in nodes.iter().filter(|&&node| declaration(node)) {
                (self.ops.statement)(self.input.native, node);
            }
            for &node in nodes {
                if node.is(c"expression_statement") {
                    for namespace in node
                        .named_children()
                        .filter(|child| child.is(c"internal_module"))
                    {
                        (self.ops.process)(self.input.native, namespace);
                    }
                } else if node.is(c"export_statement") {
                    for item in node.named_children() {
                        self.top_level_entry(item);
                    }
                } else {
                    self.top_level_entry(node);
                }
            }
        }
    }
}

/// # Safety
/// The caller lends the live file resolver, routine AST and its arena-backed names.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_process_function_body(
    input: &Input,
    ops: &Operations,
    node: RawNode,
    name: *const c_char,
    class: *const c_char,
) {
    // SAFETY: Native caller keeps the resolver and tree alive across recursive calls.
    unsafe { Context { input, ops }.function_body(node, name, class) }
}

/// # Safety
/// The caller lends the live file resolver and its complete syntax tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_process_file(
    input: &Input,
    ops: &Operations,
    root: RawNode,
) {
    if !root.is_null() {
        // SAFETY: Native caller keeps the resolver and tree alive across recursive calls.
        unsafe { Context { input, ops }.file(root) }
    }
}
