//! Determine Kotlin class and object identities during registration.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_type_node_text};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

/// # Safety
///
/// A non-null declaration borrows the live context's tree. The prefix is
/// null or a live C string and the result is allocated in the live arena.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_type_declaration_qn(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: &RawNode,
    prefix: *const c_char,
    companion: bool,
    qualified_name: &mut *const c_char,
) -> bool {
    *qualified_name = ptr::null();
    // SAFETY: The caller keeps the nodes, source, prefix, and arena live.
    unsafe {
        let mut name = ptr::null();
        if !declaration.is_null() {
            let node = BorrowedNode::from_root(declaration);
            if let Some(child) = node.field(c"name").or_else(|| name_child(node))
            {
                name =
                    cbm_kotlin_type_node_text(ctx, child.as_raw()).cast_const();
            }
        }
        if companion && (name.is_null() || *name == 0) {
            name = c"Companion".as_ptr();
        }
        if name.is_null() {
            return false;
        }
        *qualified_name = kt_join_dot(arena.cast(), prefix, name);
        true
    }
}

fn contains_interface_keyword(text: &[u8]) -> bool {
    let start = text
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\n'))
        .unwrap_or(text.len());
    let trimmed = &text[start..];
    if matches!(trimmed.first(), Some(b'c' | b'i')) {
        return trimmed.starts_with(b"interface");
    }
    let class = trimmed.windows(6).position(|word| word == b"class ");
    let interface = trimmed.windows(10).position(|word| word == b"interface ");
    interface
        .is_some_and(|interface| class.is_none_or(|class| interface < class))
}

/// # Safety
///
/// A non-null declaration borrows the live context's tree and source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_type_declaration_is_interface(
    ctx: *mut KotlinContext,
    declaration: &RawNode,
) -> bool {
    if declaration.is_null() {
        return false;
    }
    // SAFETY: The caller keeps the tree and arena-backed text live.
    unsafe {
        let node = BorrowedNode::from_root(declaration);
        let modifiers =
            child_kind(node, c"modifiers").is_some_and(|modifiers| {
                let text = cbm_kotlin_type_node_text(ctx, modifiers.as_raw());
                !text.is_null()
                    && CStr::from_ptr(text)
                        .to_bytes()
                        .windows(9)
                        .any(|word| word == b"interface")
            });
        let text = cbm_kotlin_type_node_text(ctx, declaration);
        let declaration = !text.is_null()
            && contains_interface_keyword(CStr::from_ptr(text).to_bytes());
        modifiers || declaration
    }
}
