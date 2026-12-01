//! Read PHPDoc comments and bind the variable tags used by the PHP LSP.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{TypeView, view_type};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strndup};
use crate::php_doc_type::cbm_php_resolve_phpdoc_type;
use crate::php_names::cbm_php_scope_view;
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_scopes::cbm_scope_bind;

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn isalnum(c: c_int) -> c_int;
}

fn clean(arena: *mut Arena, mut raw: &[u8]) -> *mut c_char {
    let output = unsafe { cbm_arena_alloc(arena, raw.len() + 1) }.cast::<u8>();
    if output.is_null() {
        return ptr::null_mut();
    }
    while let [b'/' | b'*' | b' ' | b'\t', rest @ ..] = raw {
        raw = rest;
    }
    let mut written = 0;
    let mut line_start = false;
    for &byte in raw {
        let value = match byte {
            b'\n' => {
                line_start = true;
                b' '
            }
            b' ' | b'\t' | b'*' if line_start => continue,
            _ => {
                line_start = false;
                byte
            }
        };
        // SAFETY: Each source byte contributes at most one output byte.
        unsafe { output.add(written).write(value) };
        written += 1;
    }
    // SAFETY: The write above initialized these bytes. The arena reserved space
    // for the final NUL, and C borrows the complete string after we mark it.
    unsafe {
        if written >= 2
            && *output.add(written - 2) == b'*'
            && *output.add(written - 1) == b'/'
        {
            written -= 2;
        }
        output.add(written).write(0);
        cbm_ffi_mark_written(output.cast(), written + 1);
    }
    output.cast()
}

/// # Safety
///
/// C lends the file arena and a nullable NUL-terminated comment.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_clean_doc(
    arena: *mut Arena,
    raw: *const c_char,
) -> *mut c_char {
    if raw.is_null() {
        return ptr::null_mut();
    }
    clean(arena, unsafe { CStr::from_ptr(raw) }.to_bytes())
}

/// # Safety
///
/// C supplies a live context, its arena, and a node from its parsed source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_fetch_leading_doc(
    ctx: *mut PhpContext,
    arena: *mut Arena,
    declaration: &RawNode,
) -> *mut c_char {
    if declaration.is_null() {
        return ptr::null_mut();
    }
    let declaration = unsafe { Node::from_root(declaration) };
    let Some(parent) = declaration.parent() else {
        return ptr::null_mut();
    };
    let mut preceding: Option<Node<'_>> = None;
    for sibling in parent.children() {
        if sibling.same_as(declaration) {
            let Some(comment) =
                preceding.filter(|node| node.kind() == c"comment")
            else {
                return ptr::null_mut();
            };
            let raw = unsafe { cbm_php_node_text(ctx, comment.as_raw()) };
            if raw.is_null() {
                return ptr::null_mut();
            }
            let raw = unsafe { CStr::from_ptr(raw) }.to_bytes();
            return if raw.starts_with(b"/**") {
                clean(arena, raw)
            } else {
                ptr::null_mut()
            };
        }
        if !matches!(
            sibling.kind().to_bytes(),
            b"attribute_group" | b"attribute_list"
        ) {
            preceding = Some(sibling);
        }
    }
    ptr::null_mut()
}

/// # Safety
///
/// C supplies a live context with an active scope, its arena, and a
/// NUL-terminated docblock. The context may be mutated by the binding callback.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_bind_doc_tags(
    ctx: *mut PhpContext,
    arena: *mut Arena,
    doc: *const c_char,
    parameters: bool,
) {
    let tag: &[u8] = if parameters { b"@param" } else { b"@var" };
    let mut text = unsafe { CStr::from_ptr(doc) }.to_bytes();
    while let Some(start) =
        text.windows(tag.len()).position(|window| window == tag)
    {
        text = &text[start + tag.len()..];
        while let [b' ' | b'\t', rest @ ..] = text {
            text = rest;
        }
        let mut depth = 0;
        let end = text
            .iter()
            .position(|byte| {
                match byte {
                    b'\n' => return true,
                    b'<' => depth += 1,
                    b'>' => depth -= 1,
                    b' ' | b'\t' | b'$' if depth == 0 => return true,
                    _ => {}
                }
                false
            })
            .unwrap_or(text.len());
        if end == 0 {
            continue;
        }
        let type_text = unsafe {
            cbm_arena_strndup(arena.cast(), text.as_ptr().cast(), end)
        };
        text = &text[end..];
        while let [b' ' | b'\t', rest @ ..] = text {
            text = rest;
        }
        let Some(name) = text.strip_prefix(b"$") else {
            continue;
        };
        let end = name
            .iter()
            .position(|&byte| {
                byte != b'_' && unsafe { isalnum(byte.into()) } == 0
            })
            .unwrap_or(name.len());
        text = &name[end..];
        if end != 0 {
            let name = unsafe {
                cbm_arena_strndup(arena.cast(), name.as_ptr().cast(), end)
            };
            // SAFETY: The parsed tag and current scope borrow the live PHP context.
            unsafe {
                let ty =
                    cbm_php_resolve_phpdoc_type(ctx, arena.cast(), type_text);
                if !name.is_null() && !matches!(view_type(ty), TypeView::Unknown)
                {
                    cbm_scope_bind(cbm_php_scope_view(ctx).scope, name, ty);
                }
            }
        }
    }
}
