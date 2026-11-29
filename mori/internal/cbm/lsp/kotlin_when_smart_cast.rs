//! Bind Kotlin `when` entry type tests in the entry's lexical scope.

use std::ffi::{c_char, c_void};

use crate::go_eval::native::Type;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_parse_type_node};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

unsafe extern "C" {
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// # Safety
/// The context, arena, and scope are live. The non-null entry borrows the
/// context's tree, and the subject name, when present, points to a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_bind_when_entry(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    scope: *mut c_void,
    subject_name: *const c_char,
    entry: &RawNode,
) {
    if entry.is_null() || subject_name.is_null() {
        return;
    }
    // SAFETY: The entry borrows the caller's live tree.
    let entry = unsafe { BorrowedNode::from_root(entry) };
    for condition in entry.named_children().filter(|child| {
        matches!(
            child.kind().to_bytes(),
            b"_when_condition" | b"when_condition" | b"type_test"
        )
    }) {
        let Some(ty) = first_descendant(condition, c"type", 3)
            .or_else(|| first_descendant(condition, c"user_type", 3))
        else {
            continue;
        };
        // SAFETY: The type node and subject borrow the live context, and the
        // scope retains arena-owned values.
        unsafe {
            let narrowed = cbm_kotlin_parse_type_node(ctx, arena, ty.as_raw());
            if !cbm_type_is_unknown(narrowed) {
                cbm_scope_bind(
                    scope,
                    cbm_arena_strdup(arena, subject_name),
                    narrowed,
                );
            }
        }
    }
}
