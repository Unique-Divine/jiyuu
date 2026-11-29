//! Bind a Kotlin top-level property with its annotated or inferred type.

use std::ffi::c_char;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

unsafe extern "C" {
    fn cbm_kotlin_field_initializer_type(
        ctx: *mut KotlinContext,
        node: &RawNode,
    ) -> Type;
    fn cbm_kotlin_bind_top_level_property(
        ctx: *mut KotlinContext,
        name: *const c_char,
        ty: Type,
    );
}

fn initializer(property: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    property.field(c"value").or_else(|| {
        property.named_children().last().filter(|node| {
            let kind = node.kind().to_bytes();
            kind.windows(10).any(|word| word == b"expression")
                || kind.windows(7).any(|word| word == b"literal")
        })
    })
}

/// # Safety
///
/// The caller lends the live context and its arena. A non-null declaration
/// is a node from the context's source tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_register_property_declaration(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: &RawNode,
) {
    if declaration.is_null() {
        return;
    }
    // SAFETY: The caller keeps the declaration's tree alive.
    let property = unsafe { BorrowedNode::from_root(declaration) };
    let Some(variable) = child_kind(property, c"variable_declaration") else {
        return;
    };
    let Some(name) = name_child(variable) else {
        return;
    };
    let annotation = [c"type", c"user_type", c"nullable_type"]
        .into_iter()
        .find_map(|kind| child_kind(variable, kind));
    // SAFETY: The nodes, context, and type records all borrow the live arena
    // or source tree.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if name.is_null() {
            return;
        }
        let ty = if let Some(node) = annotation {
            cbm_kotlin_parse_type_node(ctx, arena, node.as_raw())
        } else if let Some(node) = initializer(property) {
            cbm_kotlin_field_initializer_type(ctx, node.as_raw())
        } else {
            cbm_type_unknown()
        };
        cbm_kotlin_bind_top_level_property(ctx, name, ty);
    }
}
