//! Collect primary-constructor and class-body fields in registration order.

use std::ffi::{CStr, c_char, c_void};
use std::{mem, ptr};

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_field_initializer_type(
        ctx: *mut KotlinContext,
        node: &RawNode,
    ) -> Type;
}

struct Field {
    name: *const c_char,
    ty: Type,
}

// The context and arena are live. The parameter borrows their source tree.
unsafe fn constructor_field(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    parameter: BorrowedNode<'_>,
) -> Option<Field> {
    if parameter.kind() != c"class_parameter" {
        return None;
    }
    // SAFETY: The parameter and its descendants borrow the live tree.
    unsafe {
        let text = cbm_kotlin_type_node_text(ctx, parameter.as_raw());
        if text.is_null()
            || !CStr::from_ptr(text)
                .to_bytes()
                .windows(4)
                .any(|word| word == b"val " || word == b"var ")
        {
            return None;
        }
        let node = parameter.field(c"name").or_else(|| name_child(parameter))?;
        let name = cbm_kotlin_type_node_text(ctx, node.as_raw());
        if name.is_null() {
            return None;
        }
        let ty = parameter
            .field(c"type")
            .or_else(|| child_kind(parameter, c"user_type"))
            .or_else(|| child_kind(parameter, c"nullable_type"))
            .map_or_else(
                || cbm_type_unknown(),
                |node| cbm_kotlin_parse_type_node(ctx, arena, node.as_raw()),
            );
        Some(Field { name, ty })
    }
}

// The context and arena are live. The property borrows their source tree.
unsafe fn body_field(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    property: BorrowedNode<'_>,
) -> Option<Field> {
    if property.kind() != c"property_declaration" {
        return None;
    }
    let variable = child_kind(property, c"variable_declaration")?;
    let name = name_child(variable)?;
    // SAFETY: The property and its descendants borrow the live tree.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if name.is_null() {
            return None;
        }
        let annotation = [c"type", c"user_type", c"nullable_type"]
            .into_iter()
            .find_map(|kind| child_kind(variable, kind));
        let ty = if let Some(node) = annotation {
            cbm_kotlin_parse_type_node(ctx, arena, node.as_raw())
        } else {
            let mut ty = cbm_type_unknown();
            for child in property.named_children().filter(|node| {
                !matches!(
                    node.kind().to_bytes(),
                    b"variable_declaration" | b"modifiers"
                )
            }) {
                ty = cbm_kotlin_field_initializer_type(ctx, child.as_raw());
                if !cbm_type_is_unknown(ty) {
                    break;
                }
            }
            ty
        };
        Some(Field { name, ty })
    }
}

/// # Safety
///
/// The caller lends a live context and arena. A non-null declaration belongs
/// to the context's tree. Both lists are null-terminated and arena-owned.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_class_fields(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: &RawNode,
    field_types: &mut *mut Type,
) -> *mut *const c_char {
    *field_types = ptr::null_mut();
    if declaration.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The declaration borrows the live context's tree.
    let declaration = unsafe { BorrowedNode::from_root(declaration) };
    let parameters =
        child_kind(declaration, c"primary_constructor").map(|node| {
            first_descendant(node, c"class_parameters", 3).unwrap_or(node)
        });
    let body = child_kind(declaration, c"class_body");
    // SAFETY: Both walks borrow the same tree and live context.
    let fields = parameters
        .into_iter()
        .flat_map(BorrowedNode::named_children)
        .filter_map(|node| unsafe { constructor_field(ctx, arena, node) })
        .chain(
            body.into_iter()
                .flat_map(BorrowedNode::named_children)
                .filter_map(|node| unsafe { body_field(ctx, arena, node) }),
        );
    let mut names = [ptr::null(); 64];
    let mut types = [ptr::null(); 64];
    let mut count = 0;
    for (index, field) in fields.take(names.len() - 1).enumerate() {
        names[index] = field.name;
        types[index] = field.ty;
        count = index + 1;
    }
    if count == 0 {
        return ptr::null_mut();
    }
    let entries = count + 1;
    let name_bytes = entries * mem::size_of::<*const c_char>();
    let type_bytes = entries * mem::size_of::<Type>();
    // SAFETY: Both arrays include initialized terminators. C receives them
    // only after both allocations succeed.
    unsafe {
        let name_list =
            cbm_arena_alloc(arena, name_bytes).cast::<*const c_char>();
        let type_list = cbm_arena_alloc(arena, type_bytes).cast::<Type>();
        if name_list.is_null() || type_list.is_null() {
            return ptr::null_mut();
        }
        ptr::copy_nonoverlapping(names.as_ptr(), name_list, entries);
        ptr::copy_nonoverlapping(types.as_ptr(), type_list, entries);
        cbm_ffi_mark_written(name_list.cast(), name_bytes);
        cbm_ffi_mark_written(type_list.cast(), type_bytes);
        *field_types = type_list;
        name_list
    }
}
