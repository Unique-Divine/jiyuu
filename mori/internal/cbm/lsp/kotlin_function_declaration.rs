//! Register a Kotlin function declaration with its qualified name and signature.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_ast_signature::{
    argument_range, cbm_kotlin_ast_signature, cbm_kotlin_extension_receiver_text,
};
use crate::kotlin_declarations::name_child;
use crate::kotlin_dsl_receiver::cbm_kotlin_method_dsl_receiver;
use crate::kotlin_function_parameters::cbm_kotlin_bind_function_parameters;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_callable(
        arena: *mut Arena,
        params: *mut Type,
        count: c_int,
        result: Type,
    ) -> Type;
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
    fn cbm_kotlin_add_declared_function(
        ctx: *mut KotlinContext,
        short_name: *const c_char,
        qualified_name: *const c_char,
        receiver: *const c_char,
        signature: Type,
        min_args: c_int,
        max_args: c_int,
        decorators: *mut *const c_char,
    );
}

/// # Safety
///
/// A non-null declaration borrows the live context's tree. Non-null
/// package and enclosing names are C strings in the live context.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_register_function_declaration(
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
        let (min_args, max_args) = argument_range(ctx, function);
        cbm_kotlin_add_declared_function(
            ctx,
            short_name,
            qualified_name,
            receiver,
            signature,
            min_args,
            max_args,
            cbm_kotlin_method_dsl_receiver(ctx, arena, declaration),
        );
    }
}

/// # Safety
/// The context, arena, and declaration's tree remain live. The scope and
/// enclosing-function slots belong to the context and can change during
/// resolver callbacks. Non-null names and the receiver type remain live.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_local_function(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    enclosing_func: *mut *const c_char,
    module: *const c_char,
    package: *const c_char,
    this_type: Type,
    declaration: &RawNode,
) {
    // SAFETY: The declaration belongs to the context's live tree.
    let function = unsafe { BorrowedNode::from_root(declaration) };
    let Some(name) = function.field(c"name").or_else(|| name_child(function))
    else {
        return;
    };

    // SAFETY: The registry, slots, scope, name strings, and tree remain live.
    unsafe {
        let short_name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if short_name.is_null() {
            return;
        }
        let previous_func = *enclosing_func;
        let prefix = if previous_func.is_null() {
            module
        } else {
            previous_func
        };
        let qualified_name = kt_join_dot(arena.cast(), prefix, short_name);
        cbm_kotlin_add_declared_function(
            ctx,
            short_name,
            qualified_name,
            ptr::null(),
            ptr::null(),
            -1,
            -1,
            ptr::null_mut(),
        );

        // Bind the local name without an exact graph target. Local functions
        // have registry entries but no materialized function definitions.
        let callable =
            cbm_type_callable(arena, ptr::null_mut(), 0, cbm_type_unknown());
        cbm_scope_bind(*scope, cbm_arena_strdup(arena, short_name), callable);
        let alias = kt_join_dot(arena.cast(), package, short_name);
        cbm_kotlin_add_declared_function(
            ctx,
            short_name,
            alias,
            ptr::null(),
            ptr::null(),
            -1,
            -1,
            ptr::null_mut(),
        );

        *enclosing_func = qualified_name;
        let body = function
            .field(c"body")
            .or_else(|| {
                function
                    .children()
                    .find(|child| child.kind() == c"function_body")
            })
            .or_else(|| {
                function.children().find(|child| child.kind() == c"block")
            });
        *scope = cbm_scope_push(arena, *scope);
        cbm_kotlin_bind_function_parameters(
            ctx,
            arena,
            *scope,
            this_type,
            declaration,
        );
        if let Some(body) = body {
            cbm_kotlin_resolve_call_child(ctx, body.as_raw());
        }
        *scope = cbm_scope_pop(*scope);
        *enclosing_func = previous_func;
    }
}
