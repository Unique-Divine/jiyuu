//! Record the Kotlin DSL receiver used when resolving a method's lambda.

use std::ffi::{CStr, c_char, c_void};
use std::{mem, ptr};

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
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
    for parameter in parameters
        .indexed_children()
        .filter(|node| node.is_named() && node.kind() == c"parameter")
    {
        let receiver = parameter
            .field(c"type")
            .or_else(|| child_kind(parameter, c"type"))
            .or_else(|| child_kind(parameter, c"function_type"))
            .and_then(|ty| first_descendant(ty, c"function_type", 3))
            .and_then(|ty| {
                ty.indexed_children()
                    .find(|node| node.is_named() && node.kind() == c"user_type")
            });
        let Some(receiver) = receiver else {
            continue;
        };
        // SAFETY: The receiver and its copied text borrow the context.
        let name = unsafe {
            let text = cbm_kotlin_type_node_text(ctx, receiver.as_raw());
            if text.is_null() {
                continue;
            }
            kotlin_resolve_class_name(ctx, text)
        };
        if name.is_null() {
            continue;
        }
        // SAFETY: The result is arena-owned. Both allocations are checked
        // before writing the initialized bytes and list terminator.
        unsafe {
            let list_bytes = 2 * mem::size_of::<*const c_char>();
            let list =
                cbm_arena_alloc(arena, list_bytes).cast::<*const c_char>();
            if list.is_null() {
                return ptr::null_mut();
            }
            let prefix = b"lambda_receiver:";
            let name = CStr::from_ptr(name).to_bytes_with_nul();
            let tag_bytes = prefix.len() + name.len();
            let tag = cbm_arena_alloc(arena, tag_bytes).cast::<u8>();
            if tag.is_null() {
                return ptr::null_mut();
            }
            ptr::copy_nonoverlapping(prefix.as_ptr(), tag, prefix.len());
            ptr::copy_nonoverlapping(
                name.as_ptr(),
                tag.add(prefix.len()),
                name.len(),
            );
            list.write(tag.cast());
            list.add(1).write(ptr::null());
            cbm_ffi_mark_written(tag.cast(), tag_bytes);
            cbm_ffi_mark_written(list.cast(), list_bytes);
            return list;
        }
    }
    ptr::null_mut()
}
