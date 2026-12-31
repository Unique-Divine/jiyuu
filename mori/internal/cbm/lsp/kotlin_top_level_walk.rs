//! Walk Kotlin declarations after the file's registry has been populated.

use std::ffi::{CStr, c_char, c_void};
use std::{ptr, slice};

use crate::go_eval::native::Type;
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_function_parameters::cbm_kotlin_bind_function_parameters;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_property_delegate::cbm_kotlin_register_property_delegate;
use crate::kotlin_type_declaration::cbm_kotlin_type_declaration_qn;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

unsafe extern "C" {
    fn cbm_kotlin_visit_function_body(
        ctx: *mut KotlinContext,
        decl: &RawNode,
        function: *const c_char,
        receiver: *const c_char,
    );
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, node: &RawNode);
    fn cbm_kotlin_walk_bind_property(
        ctx: *mut KotlinContext,
        property: &RawNode,
    );
    fn cbm_kotlin_visit_block_statements(
        ctx: *mut KotlinContext,
        block: &RawNode,
    );
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_kotlin_log_top_level(
        ctx: *mut KotlinContext,
        root: &RawNode,
        owner: *const c_char,
    );
    fn cbm_kotlin_log_top_level_child(
        ctx: *mut KotlinContext,
        child: &RawNode,
        index: u32,
    );
}

struct Walk {
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    class: *mut *const c_char,
    function: *mut *const c_char,
    scope: *mut *mut c_void,
    this_type: *const Type,
    debug: bool,
}

fn owner_or_package(
    owner: *const c_char,
    package: *const c_char,
) -> *const c_char {
    if owner.is_null() { package } else { owner }
}

impl Walk {
    unsafe fn function(&self, node: BorrowedNode<'_>, owner: *const c_char) {
        let Some(name) = node.field(c"name").or_else(|| name_child(node)) else {
            return;
        };
        // SAFETY: Name and receiver text are fresh allocations in the live arena.
        unsafe {
            let name = cbm_kotlin_type_node_text(self.ctx, name.as_raw());
            if name.is_null() {
                return;
            }
            let mut receiver = ptr::null();
            if let Some(receiver_node) = node.field(c"receiver") {
                let text =
                    cbm_kotlin_type_node_text(self.ctx, receiver_node.as_raw());
                if !text.is_null() {
                    let len = CStr::from_ptr(text).count_bytes();
                    let bytes =
                        slice::from_raw_parts_mut(text.cast::<u8>(), len + 1);
                    let mut end = bytes[..len]
                        .iter()
                        .position(|&b| b == b'<')
                        .unwrap_or(len);
                    while end > 0 && bytes[end - 1] == b'?' {
                        end -= 1;
                    }
                    bytes[end] = 0;
                    receiver = kotlin_resolve_class_name(self.ctx, text);
                }
            }
            let function = kt_join_dot(
                self.arena.cast(),
                owner_or_package(owner, self.package),
                name,
            );
            cbm_kotlin_visit_function_body(
                self.ctx,
                node.as_raw(),
                function,
                owner_or_package(owner, receiver),
            );
        }
    }

    unsafe fn visit(&self, root: BorrowedNode<'_>, owner: *const c_char) {
        // SAFETY: All slots are live native context fields shared with these callbacks.
        unsafe {
            if self.debug {
                cbm_kotlin_log_top_level(self.ctx, root.as_raw(), owner);
            }
            // Register delegates before any earlier method reads their properties.
            for child in root
                .named_children()
                .filter(|node| node.kind() == c"property_declaration")
            {
                cbm_kotlin_register_property_delegate(
                    self.ctx,
                    self.class,
                    owner,
                    child.as_raw(),
                );
            }
            let prefix = owner_or_package(owner, self.package);
            for (index, node) in root.named_children().enumerate() {
                if self.debug {
                    cbm_kotlin_log_top_level_child(
                        self.ctx,
                        node.as_raw(),
                        index as u32,
                    );
                }
                match node.kind().to_bytes() {
                    b"ERROR" => self.visit(node, owner),
                    b"function_declaration" => self.function(node, owner),
                    b"class_declaration" | b"object_declaration" => {
                        let mut class = ptr::null();
                        cbm_kotlin_type_declaration_qn(
                            self.ctx,
                            self.arena,
                            node.as_raw(),
                            owner_or_package(*self.class, self.package),
                            false,
                            &mut class,
                        );
                        if class.is_null() {
                            continue;
                        }
                        let old_class = *self.class;
                        *self.class = class;
                        // Initializers and constructors see the parameters of
                        // the primary constructor. No other class does.
                        *self.scope = cbm_scope_push(self.arena, *self.scope);
                        cbm_kotlin_bind_function_parameters(
                            self.ctx,
                            self.arena,
                            *self.scope,
                            *self.this_type,
                            node.as_raw(),
                        );
                        if let Some(body) = child_kind(node, c"class_body")
                            .or_else(|| child_kind(node, c"enum_class_body"))
                        {
                            self.visit(body, class);
                        }
                        *self.scope = cbm_scope_pop(*self.scope);
                        *self.class = old_class;
                    }
                    b"companion_object" => {
                        let class = kt_join_dot(
                            self.arena.cast(),
                            prefix,
                            c"Companion".as_ptr(),
                        );
                        if let Some(body) = child_kind(node, c"class_body") {
                            self.visit(body, class);
                        }
                    }
                    b"property_declaration" => {
                        let old_function = *self.function;
                        if let Some(name) =
                            child_kind(node, c"variable_declaration")
                                .and_then(name_child)
                        {
                            let name = cbm_kotlin_type_node_text(
                                self.ctx,
                                name.as_raw(),
                            );
                            if !name.is_null() {
                                *self.function =
                                    kt_join_dot(self.arena.cast(), prefix, name);
                            }
                        }
                        cbm_kotlin_walk_bind_property(self.ctx, node.as_raw());
                        cbm_kotlin_resolve_call_child(self.ctx, node.as_raw());
                        *self.function = old_function;
                    }
                    b"secondary_constructor" | b"anonymous_initializer" => {
                        let old_function = *self.function;
                        *self.function = kt_join_dot(
                            self.arena.cast(),
                            prefix,
                            c"<init>".as_ptr(),
                        );
                        if node.kind() == c"secondary_constructor" {
                            *self.scope =
                                cbm_scope_push(self.arena, *self.scope);
                            cbm_kotlin_bind_function_parameters(
                                self.ctx,
                                self.arena,
                                *self.scope,
                                *self.this_type,
                                node.as_raw(),
                            );
                            if let Some(arguments) =
                                child_kind(node, c"constructor_delegation_call")
                            {
                                cbm_kotlin_resolve_call_child(
                                    self.ctx,
                                    arguments.as_raw(),
                                );
                            }
                            // The pinned grammar hides the block node.
                            if let Some(body) = child_kind(node, c"statements") {
                                cbm_kotlin_visit_block_statements(
                                    self.ctx,
                                    body.as_raw(),
                                );
                            }
                            *self.scope = cbm_scope_pop(*self.scope);
                        } else {
                            cbm_kotlin_resolve_call_child(
                                self.ctx,
                                node.as_raw(),
                            );
                        }
                        *self.function = old_function;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// # Safety
/// The caller lends a live context, its context slots and arena, and the
/// source tree. Non-null names are C strings owned by the context or arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_walk_top_level(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    class: *mut *const c_char,
    function: *mut *const c_char,
    scope: *mut *mut c_void,
    this_type: *const Type,
    debug: bool,
    root: &RawNode,
    owner: *const c_char,
) {
    if !root.is_null() {
        let walk = Walk {
            ctx,
            arena,
            package,
            class,
            function,
            scope,
            this_type,
            debug,
        };
        // SAFETY: The tree and slots remain live through recursive visits.
        unsafe { walk.visit(BorrowedNode::from_root(root), owner) };
    }
}
