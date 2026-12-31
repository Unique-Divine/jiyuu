//! Extract signatures from Kotlin function and constructor declarations.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{mem, ptr};

use crate::go_eval::native::{Type, cbm_type_func, cbm_type_unknown};
use crate::kotlin_constructors::arena_list;
use crate::kotlin_declarations::name_child;
use crate::kotlin_dsl_receiver::is_type_parameter;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

pub(crate) fn child_kind<'tree>(
    parent: BorrowedNode<'tree>,
    kind: &CStr,
) -> Option<BorrowedNode<'tree>> {
    parent.indexed_children().find(|child| child.kind() == kind)
}

pub(crate) fn type_kind(node: BorrowedNode<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"user_type"
            | b"nullable_type"
            | b"non_nullable_type"
            | b"parenthesized_type"
            | b"type"
    )
}

/// The type that a function extends, as `Dog` in `fun Dog.bark()`.
fn extension_receiver<'tree>(
    function: BorrowedNode<'tree>,
    name: BorrowedNode<'tree>,
) -> Option<BorrowedNode<'tree>> {
    function.field(c"receiver").or_else(|| {
        // The pinned grammar inlines the receiver before the function name.
        let name_start = name.range().start;
        function
            .named_children()
            .take_while(|child| child.range().start < name_start)
            .find(|&child| type_kind(child))
    })
}

/// Whether a function extends a type, as `fun Dog.bark()` does.
pub(crate) fn is_extension(function: BorrowedNode<'_>) -> bool {
    function
        .field(c"name")
        .or_else(|| name_child(function))
        .is_some_and(|name| extension_receiver(function, name).is_some())
}

/// # Safety
///
/// The caller lends a live context and two nodes from its source tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_extension_receiver_text(
    ctx: *mut KotlinContext,
    function: &RawNode,
    name: &RawNode,
) -> *mut c_char {
    if function.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Both nodes belong to the live declaration tree.
    let (function, name) = unsafe {
        (
            BorrowedNode::from_root(function),
            BorrowedNode::from_root(name),
        )
    };
    extension_receiver(function, name).map_or(ptr::null_mut(), |node| {
        // SAFETY: The receiver borrows the same tree and source context.
        unsafe { cbm_kotlin_type_node_text(ctx, node.as_raw()) }
    })
}

fn return_type_node(function: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    function.field(c"type").or_else(|| {
        let after_parameters =
            child_kind(function, c"function_value_parameters")
                .map_or(0, |node| node.range().end);
        function
            .named_children()
            .skip_while(|child| child.range().start < after_parameters)
            .take_while(|child| {
                !matches!(child.kind().to_bytes(), b"function_body" | b"block")
            })
            .find(|&child| type_kind(child) || child.kind() == c"function_type")
    })
}

// The context and arena are live. The function borrows the context's tree.
unsafe fn parameter_types(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    function: BorrowedNode<'_>,
) -> *mut Type {
    let Some(parameters) = function
        .field(c"parameters")
        .or_else(|| child_kind(function, c"function_value_parameters"))
    else {
        return ptr::null_mut();
    };
    let count = parameters.named_child_count() as usize;
    if count == 0 {
        return ptr::null_mut();
    }
    // SAFETY: One slot per child and one terminator fit in this allocation.
    unsafe {
        let types = cbm_arena_alloc(arena, (count + 1) * mem::size_of::<Type>())
            .cast::<Type>();
        if types.is_null() {
            return types;
        }
        let mut written = 0;
        for parameter in parameters.named_children().filter(|child| {
            matches!(child.kind().to_bytes(), b"parameter" | b"class_parameter")
        }) {
            // The grammar variants use a field or one of these direct children.
            let node = parameter.field(c"type").or_else(|| {
                [c"type", c"nullable_type", c"user_type", c"function_type"]
                    .into_iter()
                    .find_map(|kind| child_kind(parameter, kind))
            });
            // A type parameter is no class of the same name.
            let node =
                node.filter(|&node| !is_type_parameter(ctx, function, node));
            let ty = node.map_or_else(
                || cbm_type_unknown(),
                |node| cbm_kotlin_parse_type_node(ctx, arena, node.as_raw()),
            );
            types.add(written).write(ty);
            written += 1;
        }
        if written == 0 {
            return ptr::null_mut();
        }
        types.add(written).write(ptr::null());
        cbm_ffi_mark_written(
            types.cast(),
            (written + 1) * mem::size_of::<Type>(),
        );
        types
    }
}

/// The names of the parameters, as [`parameter_types`] has their types.
unsafe fn parameter_names(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    function: BorrowedNode<'_>,
) -> *mut *const c_char {
    let names: Vec<_> = child_kind(function, c"function_value_parameters")
        .into_iter()
        .flat_map(BorrowedNode::named_children)
        .filter(|child| child.kind() == c"parameter")
        .filter_map(|parameter| child_kind(parameter, c"simple_identifier"))
        .map(|name| {
            // SAFETY: The name belongs to the context's tree.
            unsafe { cbm_kotlin_type_node_text(ctx, name.as_raw()) }.cast_const()
        })
        .collect();
    // SAFETY: The caller lends the arena.
    unsafe { arena_list(arena, &names) }
}

/// The smallest and the largest number of arguments that a function takes. The
/// largest is -1 with a `vararg`, and the smallest is -1 if nothing is known. An
/// override inherits default values and cannot state them, so its smallest is 0.
///
/// # Safety
///
/// The declaration belongs to the context's tree.
pub(crate) unsafe fn argument_range(
    ctx: *mut KotlinContext,
    function: BorrowedNode<'_>,
) -> (c_int, c_int) {
    let Some(params) = child_kind(function, c"function_value_parameters") else {
        return (-1, -1);
    };
    let (mut min, mut max) = (0, 0);
    let (mut optional, mut vararg) = (false, false);
    for child in params.children() {
        match child.kind().to_bytes() {
            b"parameter_modifiers" => {
                // SAFETY: The modifiers belong to the context's tree.
                let text =
                    unsafe { cbm_kotlin_type_node_text(ctx, child.as_raw()) };
                optional = !text.is_null()
                    && unsafe { CStr::from_ptr(text) }
                        .to_bytes()
                        .windows(6)
                        .any(|word| word == b"vararg");
                vararg |= optional;
            }
            b"parameter" => {
                min += c_int::from(!optional);
                max += 1;
                optional = false;
            }
            b"=" => min -= 1,
            b"ERROR" => return (-1, -1),
            _ => {}
        }
    }
    let overrides =
        child_kind(function, c"modifiers").is_some_and(|modifiers| {
            modifiers.children().any(|modifier| {
                // SAFETY: The modifier belongs to the context's tree.
                let text =
                    unsafe { cbm_kotlin_type_node_text(ctx, modifier.as_raw()) };
                !text.is_null() && unsafe { CStr::from_ptr(text) } == c"override"
            })
        });
    (
        if overrides { 0 } else { min },
        if vararg { -1 } else { max },
    )
}

/// # Safety
///
/// The caller lends the context and its arena. A non-null declaration
/// belongs to the live tree parsed from the context's source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_ast_signature(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: &RawNode,
) -> Type {
    // SAFETY: The node borrows the live tree. All allocated type records and
    // arrays belong to the context's arena.
    unsafe {
        let mut names = ptr::null_mut();
        let mut params = ptr::null_mut();
        let mut returns = ptr::null_mut();
        if !declaration.is_null() {
            let function = BorrowedNode::from_root(declaration);
            params = parameter_types(ctx, arena, function);
            if function.kind() == c"secondary_constructor" {
                names = parameter_names(ctx, arena, function);
            } else if let Some(node) = return_type_node(function) {
                let ty = cbm_kotlin_parse_type_node(ctx, arena, node.as_raw());
                if !cbm_type_is_unknown(ty) {
                    let bytes = 2 * mem::size_of::<Type>();
                    returns = cbm_arena_alloc(arena, bytes).cast::<Type>();
                    if returns.is_null() {
                        return ptr::null();
                    }
                    returns.write(ty);
                    returns.add(1).write(ptr::null());
                    cbm_ffi_mark_written(returns.cast(), bytes);
                }
            }
        }
        cbm_type_func(arena.cast(), names, params, returns)
    }
}
