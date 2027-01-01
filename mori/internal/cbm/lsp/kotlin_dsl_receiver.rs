//! Record the Kotlin DSL receiver used when resolving a method's lambda.

use std::ffi::{CStr, c_char, c_void};
use std::{mem, ptr};

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_expression_nodes::kt_type_qn_of;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

/// Starts the decorator that names the receiver. Nothing follows it when the lambda
/// has none, and `UNKNOWN` when it has one that Mori cannot name.
pub(crate) const LAMBDA_RECEIVER: &[u8] = b"lambda_receiver:";
/// Starts the decorator that names the type of `it`, for a lambda with one parameter.
pub(crate) const LAMBDA_IT: &[u8] = b"lambda_it:";
pub(crate) const UNKNOWN: &CStr = c"?";
/// Marks a function outside a class whose lambda takes nothing that could be `it`.
pub(crate) const LAMBDA_WITHOUT_IT: &CStr = c"lambda_without_it";

/// The function type of a parameter, also as `(Page.() -> Unit)?`.
pub(crate) fn function_type(
    parameter: BorrowedNode<'_>,
) -> Option<BorrowedNode<'_>> {
    let mut node = parameter;
    loop {
        node = node.indexed_children().find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"type"
                    | b"function_type"
                    | b"nullable_type"
                    | b"parenthesized_type"
            )
        })?;
        if node.kind() == c"function_type" {
            return Some(node);
        }
    }
}

/// Whether `ty` names a type parameter of the method or of a class around it.
/// The context lends the source of both nodes.
pub(crate) unsafe fn is_type_parameter(
    ctx: *mut KotlinContext,
    method: BorrowedNode<'_>,
    ty: BorrowedNode<'_>,
) -> bool {
    // SAFETY: The text is null or a string in the arena of the context.
    let text = |node: BorrowedNode<'_>| unsafe {
        let text = cbm_kotlin_type_node_text(ctx, node.as_raw());
        (!text.is_null()).then(|| CStr::from_ptr(text))
    };
    let Some(ty) = first_descendant(ty, c"user_type", 4).and_then(text) else {
        return false;
    };
    std::iter::successors(Some(method), |node| node.parent())
        .filter_map(|node| child_kind(node, c"type_parameters"))
        .any(|parameters| {
            parameters
                .indexed_children()
                .filter_map(|parameter| {
                    child_kind(parameter, c"type_identifier")
                })
                .any(|name| text(name) == Some(ty))
        })
}

/// The full name of a type, `UNKNOWN` when it depends on the call or has no name.
unsafe fn type_name<'a>(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    method: BorrowedNode<'_>,
    ty: BorrowedNode<'_>,
) -> &'a CStr {
    // SAFETY: Both nodes borrow the live tree, and the arena owns the name.
    unsafe {
        if is_type_parameter(ctx, method, ty) {
            return UNKNOWN;
        }
        let name =
            kt_type_qn_of(cbm_kotlin_parse_type_node(ctx, arena, ty.as_raw()));
        if name.is_null() {
            UNKNOWN
        } else {
            CStr::from_ptr(name)
        }
    }
}

/// The type of the only parameter of a function type, as in `(Cart) -> Unit` or
/// `(cart: Cart) -> Unit`. Such a lambda has an `it`.
pub(crate) fn only_parameter(
    function: BorrowedNode<'_>,
) -> Option<BorrowedNode<'_>> {
    let list = child_kind(function, c"function_type_parameters")?;
    let mut types = list.named_children().filter(|node| {
        !matches!(
            node.kind().to_bytes(),
            b"line_comment" | b"multiline_comment" | b"parameter_modifiers"
        )
    });
    let first = types.next().filter(|_| types.next().is_none())?;
    if first.kind() == c"parameter" {
        first.named_children().last()
    } else {
        Some(first)
    }
}

/// Only the last parameter takes a lambda that is written after the call.
fn trailing_function_type(
    parameters: BorrowedNode<'_>,
) -> Option<BorrowedNode<'_>> {
    parameters
        .indexed_children()
        .rfind(|node| node.is_named() && node.kind() == c"parameter")
        .and_then(function_type)
}

/// The decorator list for a function outside a class: `LAMBDA_WITHOUT_IT` or null.
///
/// # Safety
/// The arena is live.
pub(crate) unsafe fn lambda_without_it(
    arena: *mut Arena,
    function: BorrowedNode<'_>,
) -> *mut *const c_char {
    let without = child_kind(function, c"function_value_parameters")
        .and_then(trailing_function_type)
        .is_some_and(|lambda| {
            child_kind(lambda, c"function_type_parameters").is_none_or(|list| {
                !list.named_children().any(|node| {
                    !matches!(
                        node.kind().to_bytes(),
                        b"line_comment" | b"multiline_comment"
                    )
                })
            })
        });
    if !without {
        return ptr::null_mut();
    }
    let bytes = 2 * mem::size_of::<*const c_char>();
    // SAFETY: The checked allocation has room for the entry and the terminator.
    unsafe {
        let list = cbm_arena_alloc(arena, bytes).cast::<*const c_char>();
        if !list.is_null() {
            list.write(LAMBDA_WITHOUT_IT.as_ptr());
            list.add(1).write(ptr::null());
            cbm_ffi_mark_written(list.cast(), bytes);
        }
        list
    }
}

unsafe fn tag(arena: *mut Arena, prefix: &[u8], name: &CStr) -> *const c_char {
    let name = name.to_bytes_with_nul();
    let bytes = prefix.len() + name.len();
    // SAFETY: The checked allocation has room for both parts.
    unsafe {
        let tag = cbm_arena_alloc(arena, bytes).cast::<u8>();
        if !tag.is_null() {
            ptr::copy_nonoverlapping(prefix.as_ptr(), tag, prefix.len());
            ptr::copy_nonoverlapping(
                name.as_ptr(),
                tag.add(prefix.len()),
                name.len(),
            );
            cbm_ffi_mark_written(tag.cast(), bytes);
        }
        tag.cast()
    }
}

/// # Safety
///
/// A non-null method borrows the live context's tree. The caller lends its
/// arena, which owns the returned null-terminated decorator list.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_method_dsl_receiver(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    method: &RawNode,
) -> *mut *const c_char {
    if method.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The caller keeps the method's tree alive.
    let method = unsafe { BorrowedNode::from_root(method) };
    let Some(parameters) = child_kind(method, c"function_value_parameters")
    else {
        return ptr::null_mut();
    };
    let Some(function) = trailing_function_type(parameters) else {
        return ptr::null_mut();
    };
    let receiver = child_kind(function, c"receiver_type")
        .and_then(|node| node.indexed_children().find(|node| node.is_named()));
    // SAFETY: The names borrow the live arena. The allocations are checked
    // before writing the entries and the list terminator.
    unsafe {
        let name = |ty| type_name(ctx, arena, method, ty);
        let receiver = tag(arena, LAMBDA_RECEIVER, receiver.map_or(c"", name));
        let it = only_parameter(function)
            .map_or(ptr::null(), |ty| tag(arena, LAMBDA_IT, name(ty)));
        let list_bytes = 3 * mem::size_of::<*const c_char>();
        let list = cbm_arena_alloc(arena, list_bytes).cast::<*const c_char>();
        if receiver.is_null() || list.is_null() {
            return ptr::null_mut();
        }
        list.write(receiver);
        list.add(1).write(it);
        list.add(2).write(ptr::null());
        cbm_ffi_mark_written(list.cast(), list_bytes);
        list
    }
}
