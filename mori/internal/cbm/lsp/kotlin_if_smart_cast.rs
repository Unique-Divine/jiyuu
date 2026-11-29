//! Bind the narrowed type of a Kotlin `if` condition's identifier.

use std::ffi::{CStr, c_char, c_void};

use crate::go_eval::native::Type;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// # Safety
/// The caller lends a live context, arena, scope, and condition node from its tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_apply_if_smart_cast(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut c_void,
    condition: &RawNode,
    then_branch: bool,
) {
    if condition.is_null() || !then_branch {
        return;
    }
    // SAFETY: The non-null node comes from the caller's live tree.
    let condition = unsafe { BorrowedNode::from_root(condition) };
    match condition.kind().to_bytes() {
        b"is_expression" => {}
        b"check_expression" => {
            // SAFETY: The context owns the source and the extracted C string.
            let text =
                unsafe { cbm_kotlin_type_node_text(ctx, condition.as_raw()) };
            if text.is_null() {
                return;
            }
            let text = unsafe { CStr::from_ptr(text) }.to_bytes();
            // Preserve the source-text check used to distinguish type tests from membership.
            if !text.windows(4).any(|bytes| bytes == b" is ")
                && !text.windows(3).any(|bytes| bytes == b"!is")
            {
                return;
            }
        }
        _ => return,
    }
    let Some(left) = condition.named_children().next() else {
        return;
    };
    let Some(right) = condition.named_children().last() else {
        return;
    };
    if !matches!(left.kind().to_bytes(), b"identifier" | b"simple_identifier") {
        return;
    }
    // SAFETY: Both nodes are from the context's tree. The bound type and name
    // are arena-owned and live with the scope.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, left.as_raw());
        if name.is_null() {
            return;
        }
        let ty = cbm_kotlin_parse_type_node(ctx, arena, right.as_raw());
        if !cbm_type_is_unknown(ty) {
            cbm_scope_bind(scope, cbm_arena_strdup(arena, name), ty);
        }
    }
}
