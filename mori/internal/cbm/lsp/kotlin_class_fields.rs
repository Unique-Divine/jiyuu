//! Collect primary-constructor and class-body fields in registration order.

use std::ffi::{CStr, c_char, c_void};
use std::{mem, ptr};

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_constructors::context_source;
use crate::kotlin_declarations::name_child;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_member_lookup::parameters_name;
use crate::kotlin_type_imports::function_parameters;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_parse_type_node,
    cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strndup};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

const MAX_FIELDS: usize = 63;

struct Field {
    name: *const c_char,
    ty: Type,
    /// The entry for what the function in the property takes.
    function: Option<(*const c_char, Type)>,
    private: bool,
}

/// Parallel null-terminated lists, or two null pointers without a field.
pub(crate) struct FieldList {
    pub(crate) names: *mut *const c_char,
    pub(crate) types: *mut Type,
}

/// Whether the declaration is marked `private`.
///
/// # Safety
///
/// The declaration borrows the tree of the live context.
pub(crate) unsafe fn is_private(
    ctx: *mut KotlinContext,
    declaration: BorrowedNode<'_>,
) -> bool {
    child_kind(declaration, c"modifiers").is_some_and(|modifiers| {
        // SAFETY: The modifiers borrow the context's tree and source.
        unsafe {
            let text = cbm_kotlin_type_node_text(ctx, modifiers.as_raw());
            !text.is_null()
                && CStr::from_ptr(text)
                    .to_bytes()
                    .split(u8::is_ascii_whitespace)
                    .any(|word| word == b"private")
        }
    })
}

// The context and arena are live. The property borrows their source tree.
unsafe fn function_entry(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    name: *const c_char,
    property: BorrowedNode<'_>,
) -> Option<(*const c_char, Type)> {
    // SAFETY: The context keeps its source alive, and the arena copies the text.
    unsafe {
        let text = function_parameters(property, context_source(ctx))?;
        let text = cbm_arena_strndup(arena, text.as_ptr().cast(), text.len());
        Some((
            parameters_name(arena, name),
            cbm_type_named(arena.cast(), text),
        ))
    }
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
        let private = is_private(ctx, parameter);
        let function = function_entry(ctx, arena, name, parameter);
        Some(Field {
            name,
            ty,
            function,
            private,
        })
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
                ty = cbm_kotlin_eval_expression_type(ctx, child.as_raw());
                if !cbm_type_is_unknown(ty) {
                    break;
                }
            }
            ty
        };
        let private = is_private(ctx, property);
        let function = function_entry(ctx, arena, name, property);
        Some(Field {
            name,
            ty,
            function,
            private,
        })
    }
}

/// # Safety
///
/// The arena is live, and the fields' names and types belong to it.
unsafe fn field_list<'a>(
    arena: *mut Arena,
    fields: impl Iterator<Item = &'a Field>,
) -> FieldList {
    let (mut names, mut types): (Vec<_>, Vec<_>) = fields
        .flat_map(|field| [Some((field.name, field.ty)), field.function])
        .flatten()
        .unzip();
    let mut list = FieldList {
        names: ptr::null_mut(),
        types: ptr::null_mut(),
    };
    if names.is_empty() {
        return list;
    }
    names.push(ptr::null());
    types.push(ptr::null());
    let name_bytes = mem::size_of_val(names.as_slice());
    let type_bytes = mem::size_of_val(types.as_slice());
    // SAFETY: Both arrays include initialized terminators. The caller receives
    // them only after both allocations succeed.
    unsafe {
        let name_list =
            cbm_arena_alloc(arena, name_bytes).cast::<*const c_char>();
        let type_list = cbm_arena_alloc(arena, type_bytes).cast::<Type>();
        if name_list.is_null() || type_list.is_null() {
            return list;
        }
        ptr::copy_nonoverlapping(names.as_ptr(), name_list, names.len());
        ptr::copy_nonoverlapping(types.as_ptr(), type_list, types.len());
        cbm_ffi_mark_written(name_list.cast(), name_bytes);
        cbm_ffi_mark_written(type_list.cast(), type_bytes);
        list.names = name_list;
        list.types = type_list;
        list
    }
}

/// All fields of a class, and those that a subclass can see.
///
/// # Safety
///
/// The caller lends a live context and arena. The declaration belongs to the
/// context's tree.
pub(crate) unsafe fn class_fields(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: BorrowedNode<'_>,
) -> (FieldList, FieldList) {
    let parameters =
        child_kind(declaration, c"primary_constructor").map(|node| {
            first_descendant(node, c"class_parameters", 3).unwrap_or(node)
        });
    let body = child_kind(declaration, c"class_body");
    // SAFETY: Both walks borrow the same tree and live context.
    unsafe {
        let fields: Vec<_> = parameters
            .into_iter()
            .flat_map(BorrowedNode::named_children)
            .filter_map(|node| constructor_field(ctx, arena, node))
            .chain(
                body.into_iter()
                    .flat_map(BorrowedNode::named_children)
                    .filter_map(|node| body_field(ctx, arena, node)),
            )
            .take(MAX_FIELDS)
            .collect();
        (
            field_list(arena, fields.iter()),
            field_list(arena, fields.iter().filter(|field| !field.private)),
        )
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
    unsafe {
        let declaration = BorrowedNode::from_root(declaration);
        let (fields, _) = class_fields(ctx, arena, declaration);
        *field_types = fields.types;
        fields.names
    }
}
