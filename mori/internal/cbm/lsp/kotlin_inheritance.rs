//! Extract the parent types recorded for Kotlin classes and objects.

use std::ffi::{CStr, c_char, c_void};
use std::{mem, ptr};

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

pub(crate) fn first_descendant<'tree>(
    node: BorrowedNode<'tree>,
    kind: &CStr,
    depth: u32,
) -> Option<BorrowedNode<'tree>> {
    if depth == 0 {
        return None;
    }
    if node.kind() == kind {
        return Some(node);
    }
    node.indexed_children()
        .find_map(|child| first_descendant(child, kind, depth - 1))
}

/// # Safety
///
/// The caller lends a live context and its arena. A non-null declaration
/// belongs to the context's source tree. The result is owned by the arena.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_inheritance(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    declaration: &RawNode,
    class: bool,
) -> *mut *const c_char {
    if declaration.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The declaration borrows the context's live tree.
    let declaration = unsafe { BorrowedNode::from_root(declaration) };
    let delegations =
        child_kind(declaration, c"delegation_specifiers").unwrap_or(declaration);
    let mut parents = [ptr::null(); 16];
    let mut count = 0;
    for specifier in delegations
        .indexed_children()
        .filter(|child| child.kind() == c"delegation_specifier")
    {
        let user_type =
            first_descendant(specifier, c"user_type", 4).or_else(|| {
                if class {
                    first_descendant(specifier, c"constructor_invocation", 4)
                        .and_then(|ctor| first_descendant(ctor, c"user_type", 3))
                } else {
                    None
                }
            });
        let Some(user_type) = user_type else {
            continue;
        };
        // SAFETY: The helper returns writable text in the caller's live arena.
        let resolved = unsafe {
            let name = cbm_kotlin_type_node_text(ctx, user_type.as_raw());
            if name.is_null() {
                continue;
            }
            if let Some(end) = CStr::from_ptr(name)
                .to_bytes()
                .iter()
                .position(|&byte| byte == b'<')
            {
                name.add(end).write(0);
            }
            kotlin_resolve_class_name(ctx, name)
        };
        if !resolved.is_null() {
            parents[count] = resolved;
            count += 1;
            if count == parents.len() - 1 {
                break;
            }
        }
    }
    if count == 0 {
        return ptr::null_mut();
    }
    let bytes = (count + 1) * mem::size_of::<*const c_char>();
    // SAFETY: The C registry receives the initialized, null-terminated
    // prefix, copied into the caller's arena.
    unsafe {
        let inherited = cbm_arena_alloc(arena, bytes).cast::<*const c_char>();
        if !inherited.is_null() {
            ptr::copy_nonoverlapping(parents.as_ptr(), inherited, count + 1);
            cbm_ffi_mark_written(inherited.cast(), bytes);
        }
        inherited
    }
}
