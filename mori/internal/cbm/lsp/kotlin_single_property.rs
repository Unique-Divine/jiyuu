//! Bind a single Kotlin property in the current lexical scope.

use std::ffi::{c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_expression_nodes::cbm_kotlin_exact_callable_reference_target;
use crate::kotlin_property_delegate::cbm_kotlin_register_property_delegate;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_parse_type_node,
    cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_scope_bind_callable(
        scope: *mut c_void,
        name: *const c_char,
        ty: Type,
        callable: *const c_char,
    );
    fn cbm_kotlin_clear_lexical_delegate_binding(
        ctx: *mut KotlinContext,
        scope: *const c_void,
        name: *const c_char,
    );
}

/// # Safety
/// The declaration borrows the context's live tree. The arena, registry,
/// current-scope slot, and enclosing-class slot stay live across callbacks.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_bind_single_property(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    enclosing_class: *const *const c_char,
    property: &RawNode,
) {
    // SAFETY: The node and its descendants belong to the caller's live tree.
    let property = unsafe { BorrowedNode::from_root(property) };
    let Some(variable) = child_kind(property, c"variable_declaration") else {
        return;
    };
    let Some(name) = name_child(variable) else {
        return;
    };
    let annotation = [c"type", c"user_type", c"nullable_type"]
        .into_iter()
        .find_map(|kind| child_kind(variable, kind));

    // SAFETY: Names, types, and the current scope belong to the live context.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if name.is_null() {
            return;
        }
        if child_kind(property, c"property_delegate").is_some() {
            cbm_kotlin_register_property_delegate(
                ctx,
                enclosing_class,
                ptr::null(),
                property.as_raw(),
            );
        } else {
            cbm_kotlin_clear_lexical_delegate_binding(ctx, *scope, name);
        }

        let mut initializer = None;
        let mut ty = annotation.map_or_else(
            || cbm_type_unknown(),
            |node| cbm_kotlin_parse_type_node(ctx, arena, node.as_raw()),
        );
        for child in property.named_children().filter(|child| {
            !matches!(
                child.kind().to_bytes(),
                b"variable_declaration" | b"modifiers" | b"property_delegate"
            )
        }) {
            if initializer.is_none()
                || !cbm_kotlin_exact_callable_reference_target(
                    ctx,
                    *scope,
                    registry,
                    child.as_raw(),
                )
                .is_null()
            {
                initializer = Some(child);
            }
            if annotation.is_none() {
                let candidate =
                    cbm_kotlin_eval_expression_type(ctx, child.as_raw());
                if !cbm_type_is_unknown(candidate) {
                    ty = candidate;
                    break;
                }
            }
        }
        let callable = initializer.map_or(ptr::null(), |node| {
            cbm_kotlin_exact_callable_reference_target(
                ctx,
                *scope,
                registry,
                node.as_raw(),
            )
        });
        cbm_scope_bind_callable(
            *scope,
            cbm_arena_strdup(arena, name),
            ty,
            callable,
        );
    }
}
