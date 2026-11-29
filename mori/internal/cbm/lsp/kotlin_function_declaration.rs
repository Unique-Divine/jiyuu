//! Register a Kotlin function declaration with its qualified name and signature.

use std::ffi::{CStr, c_char};

use crate::go_eval::native::Type;
use crate::kotlin_ast_signature::{
    cbm_kotlin_ast_signature, cbm_kotlin_extension_receiver_text,
};
use crate::kotlin_declarations::name_child;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

unsafe extern "C" {
    fn cbm_kotlin_add_declared_function(
        ctx: *mut KotlinContext,
        short_name: *const c_char,
        qualified_name: *const c_char,
        receiver: *const c_char,
        signature: Type,
    );
}

/// # Safety
///
/// A non-null declaration borrows the live context's tree. Non-null
/// package and enclosing names are C strings in the live context.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_register_function_declaration(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: &RawNode,
    package: *const c_char,
    enclosing: *const c_char,
) {
    if declaration.is_null() {
        return;
    }
    // SAFETY: The declaration borrows the context's tree.
    let function = unsafe { BorrowedNode::from_root(declaration) };
    let Some(name) = function.field(c"name").or_else(|| name_child(function))
    else {
        return;
    };
    // SAFETY: The parsed nodes and arena-backed text borrow the live context.
    unsafe {
        let short_name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if short_name.is_null() {
            return;
        }
        let text =
            cbm_kotlin_extension_receiver_text(ctx, declaration, name.as_raw());
        let mut prefix = if enclosing.is_null() {
            package
        } else {
            enclosing
        };
        let mut receiver = enclosing;
        if !text.is_null() {
            let bytes = CStr::from_ptr(text).to_bytes();
            let mut len = bytes
                .iter()
                .position(|&byte| byte == b'<')
                .unwrap_or(bytes.len());
            while len > 0
                && matches!(bytes[len - 1], b'?' | b' ' | b'\t' | b'\n')
            {
                len -= 1;
            }
            if len > 0 {
                text.add(len).write(0);
                receiver = kotlin_resolve_class_name(ctx, text);
                prefix = package;
            }
        }
        let qualified_name = kt_join_dot(arena.cast(), prefix, short_name);
        let signature = cbm_kotlin_ast_signature(ctx, arena, declaration);
        cbm_kotlin_add_declared_function(
            ctx,
            short_name,
            qualified_name,
            receiver,
            signature,
        );
    }
}
