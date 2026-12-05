//! Register the classes, objects, and members declared in a Kotlin file.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::go_eval::native::Type;
use crate::kotlin_ast_signature::{cbm_kotlin_ast_signature, child_kind};
use crate::kotlin_class_fields::cbm_kotlin_class_fields;
use crate::kotlin_declarations::name_child;
use crate::kotlin_dsl_receiver::cbm_kotlin_method_dsl_receiver;
use crate::kotlin_inheritance::cbm_kotlin_inheritance;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_type_declaration::{
    cbm_kotlin_type_declaration_is_interface, cbm_kotlin_type_declaration_qn,
};
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_type_node_text};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

unsafe extern "C" {
    fn cbm_kotlin_add_local_type(
        ctx: *mut KotlinContext,
        qualified: *const c_char,
        parents: *mut *const c_char,
        field_names: *mut *const c_char,
        field_types: *mut Type,
        interface: bool,
        object: bool,
    );
    fn cbm_kotlin_add_local_method(
        ctx: *mut KotlinContext,
        qualified: *const c_char,
        short: *const c_char,
        receiver: *const c_char,
        signature: Type,
        decorators: *mut *const c_char,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Class,
    Object,
    Companion,
}

struct Registration {
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    enclosing: *mut *const c_char,
    companion: *mut *const c_char,
}

impl Registration {
    // The node, context slots, and arena stay live for the registry walk.
    unsafe fn register(&self, node: BorrowedNode<'_>, kind: Kind) {
        // SAFETY: The callbacks borrow the same context and tree.
        unsafe {
            let prefix =
                if (*self.enclosing).is_null() && kind != Kind::Companion {
                    self.package
                } else {
                    *self.enclosing
                };
            let mut qualified = ptr::null();
            let named = cbm_kotlin_type_declaration_qn(
                self.ctx,
                self.arena,
                node.as_raw(),
                prefix,
                kind == Kind::Companion,
                &mut qualified,
            );
            let class = kind == Kind::Class;
            if !named || (class && qualified.is_null()) {
                return;
            }

            let parents = cbm_kotlin_inheritance(
                self.ctx,
                self.arena,
                node.as_raw(),
                class,
            );
            let interface = class
                && cbm_kotlin_type_declaration_is_interface(
                    self.ctx,
                    node.as_raw(),
                );
            let mut field_types = ptr::null_mut();
            let field_names = if class {
                cbm_kotlin_class_fields(
                    self.ctx,
                    self.arena,
                    node.as_raw(),
                    &mut field_types,
                )
            } else {
                ptr::null_mut()
            };
            cbm_kotlin_add_local_type(
                self.ctx,
                qualified,
                parents,
                field_names,
                field_types,
                interface,
                !class,
            );

            let body = child_kind(node, c"class_body")
                .or_else(|| child_kind(node, c"enum_class_body"));
            let Some(body) = body else {
                return;
            };
            let previous_class = self.enclosing.replace(qualified);
            let previous_companion = *self.companion;
            if kind == Kind::Companion {
                *self.companion = qualified;
            }
            for member in body.named_children() {
                self.register_member(member, qualified);
            }
            *self.enclosing = previous_class;
            *self.companion = previous_companion;
        }
    }

    // The member and receiver borrow the live tree and registry arena.
    unsafe fn register_member(
        &self,
        node: BorrowedNode<'_>,
        receiver: *const c_char,
    ) {
        // SAFETY: All native work is synchronous and uses the live context.
        unsafe {
            let (name, method) = match node.kind().to_bytes() {
                b"function_declaration" => {
                    let Some(name) =
                        node.field(c"name").or_else(|| name_child(node))
                    else {
                        return;
                    };
                    let name =
                        cbm_kotlin_type_node_text(self.ctx, name.as_raw());
                    if name.is_null() {
                        return;
                    }
                    (name.cast_const(), true)
                }
                b"secondary_constructor" => (c"<init>".as_ptr(), false),
                b"object_declaration" => {
                    let text =
                        cbm_kotlin_type_node_text(self.ctx, node.as_raw());
                    let companion = !text.is_null()
                        && CStr::from_ptr(text)
                            .to_bytes()
                            .windows(9)
                            .any(|part| part == b"companion");
                    self.register(
                        node,
                        if companion {
                            Kind::Companion
                        } else {
                            Kind::Object
                        },
                    );
                    return;
                }
                b"companion_object" => {
                    self.register(node, Kind::Companion);
                    return;
                }
                b"class_declaration" => {
                    self.register(node, Kind::Class);
                    return;
                }
                _ => return,
            };
            let qualified = kt_join_dot(self.arena.cast(), receiver, name);
            let signature =
                cbm_kotlin_ast_signature(self.ctx, self.arena, node.as_raw());
            let decorators = if method {
                cbm_kotlin_method_dsl_receiver(
                    self.ctx,
                    self.arena,
                    node.as_raw(),
                )
            } else {
                ptr::null_mut()
            };
            cbm_kotlin_add_local_method(
                self.ctx, qualified, name, receiver, signature, decorators,
            );
        }
    }
}

/// # Safety
///
/// The caller lends a live context, its arena and distinct context slots,
/// a non-null declaration from its tree, and a null or live package name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_register_local_type(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    package: *const c_char,
    enclosing: *mut *const c_char,
    companion: *mut *const c_char,
    node: &RawNode,
    object: bool,
) {
    let registration = Registration {
        ctx,
        arena,
        package,
        enclosing,
        companion,
    };
    let kind = if object { Kind::Object } else { Kind::Class };
    // SAFETY: The declaration belongs to the context's tree.
    unsafe { registration.register(BorrowedNode::from_root(node), kind) };
}
