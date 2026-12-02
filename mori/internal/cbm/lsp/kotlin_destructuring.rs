//! Resolve Kotlin component calls and bind names in destructuring declarations.

use std::ffi::{c_char, c_void};
use std::io::Write;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_declarations::name_child;
use crate::kotlin_expression_nodes::{
    cbm_kotlin_registered_func_qn, kotlin_lookup_method, kt_type_qn_of,
};
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_kotlin_emit_destructure_call(
        ctx: *mut KotlinContext,
        qn: *const c_char,
        site: &RawNode,
    );
}

/// # Safety
/// Both nodes borrow the live context's tree. The arena and current-scope
/// slot remain live across callbacks that can change the scope.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_bind_destructuring(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut *mut c_void,
    property: &RawNode,
    variables: &RawNode,
) {
    // SAFETY: Nodes, context, and storage belong to the caller.
    unsafe {
        let property = BorrowedNode::from_root(property);
        let variables = BorrowedNode::from_root(variables);
        let Some(initializer) = property
            .named_children()
            .filter(|child| {
                !matches!(
                    child.kind().to_bytes(),
                    b"modifiers" | b"multi_variable_declaration"
                )
            })
            .last()
        else {
            return;
        };
        let ty = cbm_kotlin_eval_expression_type(ctx, initializer.as_raw());
        if cbm_type_is_unknown(ty) {
            return;
        }
        let receiver = kt_type_qn_of(ty);
        for (index, variable) in variables.named_children().enumerate() {
            if variable.kind() != c"variable_declaration" {
                continue;
            }
            if !receiver.is_null() {
                // The C resolver's 16-byte buffer truncates long component names.
                let mut method = [0; 16];
                let _ = write!(&mut &mut method[..15], "component{}", index + 1);
                cbm_ffi_mark_written(method.as_ptr().cast(), method.len());
                let found =
                    kotlin_lookup_method(ctx, receiver, method.as_ptr().cast());
                if !found.is_null() {
                    let target = cbm_kotlin_registered_func_qn(found);
                    if !target.is_null() {
                        cbm_kotlin_emit_destructure_call(
                            ctx,
                            target,
                            property.as_raw(),
                        );
                    }
                }
            }
            if let Some(name) = name_child(variable) {
                let name = cbm_kotlin_type_node_text(ctx, name.as_raw());
                if !name.is_null() {
                    cbm_scope_bind(
                        *scope,
                        cbm_arena_strdup(arena, name),
                        cbm_type_unknown(),
                    );
                }
            }
        }
    }
}
