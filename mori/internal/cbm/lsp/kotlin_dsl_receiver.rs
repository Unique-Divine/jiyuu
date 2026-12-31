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
/// has none, or one that depends on the call.
pub(crate) const LAMBDA_RECEIVER: &[u8] = b"lambda_receiver:";

/// The function type of a parameter, also as `(Page.() -> Unit)?`.
fn function_type(parameter: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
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

/// Whether `receiver` names a type parameter of the method or of a class around
/// it. The context lends the source of both nodes.
unsafe fn is_type_parameter(
    ctx: *mut KotlinContext,
    method: BorrowedNode<'_>,
    receiver: BorrowedNode<'_>,
) -> bool {
    // SAFETY: The text is null or a string in the arena of the context.
    let text = |node: BorrowedNode<'_>| unsafe {
        let text = cbm_kotlin_type_node_text(ctx, node.as_raw());
        (!text.is_null()).then(|| CStr::from_ptr(text))
    };
    let Some(receiver) =
        first_descendant(receiver, c"user_type", 4).and_then(text)
    else {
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
                .any(|name| text(name) == Some(receiver))
        })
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
    // Only the last parameter takes a lambda that is written after the call.
    let Some(function) = parameters
        .indexed_children()
        .filter(|node| node.is_named() && node.kind() == c"parameter")
        .last()
        .and_then(function_type)
    else {
        return ptr::null_mut();
    };
    // SAFETY: The method borrows the live tree of the context.
    let receiver = child_kind(function, c"receiver_type")
        .and_then(|node| node.indexed_children().find(|node| node.is_named()))
        .filter(|&receiver| unsafe {
            !is_type_parameter(ctx, method, receiver)
        });
    // SAFETY: The names borrow the live arena. Both allocations are checked
    // before writing the initialized bytes and list terminator.
    unsafe {
        let name = receiver.map_or(ptr::null(), |receiver| {
            kt_type_qn_of(cbm_kotlin_parse_type_node(
                ctx,
                arena,
                receiver.as_raw(),
            ))
        });
        let name = if name.is_null() {
            c""
        } else {
            CStr::from_ptr(name)
        };
        let list_bytes = 2 * mem::size_of::<*const c_char>();
        let list = cbm_arena_alloc(arena, list_bytes).cast::<*const c_char>();
        if list.is_null() {
            return ptr::null_mut();
        }
        let name = name.to_bytes_with_nul();
        let tag_bytes = LAMBDA_RECEIVER.len() + name.len();
        let tag = cbm_arena_alloc(arena, tag_bytes).cast::<u8>();
        if tag.is_null() {
            return ptr::null_mut();
        }
        ptr::copy_nonoverlapping(
            LAMBDA_RECEIVER.as_ptr(),
            tag,
            LAMBDA_RECEIVER.len(),
        );
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            tag.add(LAMBDA_RECEIVER.len()),
            name.len(),
        );
        list.write(tag.cast());
        list.add(1).write(ptr::null());
        cbm_ffi_mark_written(tag.cast(), tag_bytes);
        cbm_ffi_mark_written(list.cast(), list_bytes);
        list
    }
}
