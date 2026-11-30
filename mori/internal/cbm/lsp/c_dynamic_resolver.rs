//! Find a function name in a call used as a dynamic resolver.

use std::ffi::{CStr, c_char};
use std::ptr::null;

use crate::ffi_output::write;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strndup};
use crate::node_helpers::cbm_node_text;

/// The caller lends the expression's source and the live arena.
unsafe fn is_named_cast(
    arena: *mut Arena,
    source: *const c_char,
    call: BorrowedNode<'_>,
) -> bool {
    let Some(function) = call.field(c"function") else {
        return false;
    };
    let name = match function.kind().to_bytes() {
        b"template_function" => function.field(c"name"),
        b"identifier" => Some(function),
        _ => None,
    };
    let Some(name) = name else {
        return false;
    };
    // SAFETY: The name borrows the same live tree as the call. The copied
    // spelling is NUL-terminated and remains in the arena.
    unsafe {
        let text = cbm_node_text(arena.cast(), *name.as_raw(), source);
        !text.is_null()
            && matches!(
                CStr::from_ptr(text).to_bytes(),
                b"static_cast"
                    | b"reinterpret_cast"
                    | b"dynamic_cast"
                    | b"const_cast"
            )
    }
}

/// The caller lends the expression's source and the live arena.
unsafe fn extract(
    arena: *mut Arena,
    source: *const c_char,
    mut node: BorrowedNode<'_>,
    has_cast: &mut bool,
) -> Option<*const c_char> {
    // SAFETY: The arena and source stay live while borrowing or copying
    // text from the expression and its children.
    unsafe {
        for _ in 0..8 {
            node = match node.kind().to_bytes() {
                b"cast_expression"
                | b"static_cast_expression"
                | b"reinterpret_cast_expression"
                | b"dynamic_cast_expression"
                | b"const_cast_expression" => {
                    *has_cast = true;
                    node.named_children().last()?
                }
                // Named C++ casts can appear as template function calls.
                b"call_expression" if is_named_cast(arena, source, node) => {
                    *has_cast = true;
                    node.field(c"arguments")?.named_children().next()?
                }
                _ => break,
            };
        }
        if node.kind() != c"call_expression" {
            return None;
        }
        for arg in node.field(c"arguments")?.named_children() {
            if !matches!(
                arg.kind().to_bytes(),
                b"string_literal" | b"raw_string_literal"
            ) {
                continue;
            }
            let text = cbm_node_text(arena.cast(), *arg.as_raw(), source);
            if text.is_null() {
                continue;
            }
            let text = CStr::from_ptr(text).to_bytes();
            let Some(text) = text
                .strip_prefix(b"\"")
                .and_then(|text| text.strip_suffix(b"\""))
            else {
                continue;
            };
            let name =
                cbm_arena_strndup(arena, text.as_ptr().cast(), text.len());
            if !name.is_null()
                && !text.is_empty()
                && !text
                    .iter()
                    .any(|&byte| matches!(byte, b' ' | b'/' | b'\\' | b'.'))
            {
                return Some(name);
            }
        }
    }
    None
}

/// A live expression borrows its source. The caller lends the arena and a
/// writable cast flag. A null expression leaves that flag untouched.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_extract_dll_resolve_name(
    arena: *mut Arena,
    source: *const c_char,
    expr: RawNode,
    out_has_cast: *mut bool,
) -> *const c_char {
    if expr.is_null() {
        return null();
    }
    // SAFETY: The caller lends the live tree and source and owns the output flag.
    unsafe {
        let expr = BorrowedNode::from_root(&expr);
        let mut has_cast = false;
        let name = extract(arena, source, expr, &mut has_cast).unwrap_or(null());
        write(out_has_cast, has_cast);
        name
    }
}
