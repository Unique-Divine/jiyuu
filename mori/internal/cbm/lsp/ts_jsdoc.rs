//! JSDoc parameter and return tags used by the JavaScript resolver.

use std::ffi::{CStr, c_char, c_uint, c_void};
use std::ptr::{copy_nonoverlapping, null};
use std::slice;

use crate::go_eval::native::Type;
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_alloc,
    cbm_registry_first_own_func,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_type_text::ffi::{cbm_type_func, mark_written};

const MAX_PARAMS: usize = 16;

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
}

type EmitTag = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    usize,
    *const c_char,
    usize,
);

fn skip_horizontal_space(text: &[u8]) -> &[u8] {
    let count = text
        .iter()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    &text[count..]
}

fn scan_tags(mut text: &[u8], mut emit: impl FnMut(&[u8], Option<&[u8]>)) {
    while let Some(at) = text.iter().position(|&b| b == b'@') {
        text = &text[at + 1..];
        let tag_len = text.iter().take_while(|b| b.is_ascii_lowercase()).count();
        let (tag, after_tag) = text.split_at(tag_len);
        text = after_tag;
        if !matches!(tag, b"param" | b"return" | b"returns") {
            continue;
        }

        text = skip_horizontal_space(text);
        let Some(body) = text.strip_prefix(b"{") else {
            continue;
        };
        let mut depth = 1;
        let Some(close) = body.iter().position(|&b| {
            match b {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let ty = &body[..close];
        text = &body[close + 1..];

        if tag == b"param" {
            text = skip_horizontal_space(text);
            let name_len = text
                .iter()
                .take_while(|&&b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.')
                })
                .count();
            let (name, remaining) = text.split_at(name_len);
            text = remaining;
            // The resolver parses the type even when the parameter name is empty.
            emit(ty, Some(name));
        } else {
            emit(ty, None);
        }
    }
}

/// # Safety
/// Non-null `text` must point to `len` readable bytes for this call. The
/// callback borrows both byte slices only until it returns. A null name
/// denotes a return tag.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_scan_jsdoc(
    text: *const c_char,
    len: usize,
    context: *mut c_void,
    emit: EmitTag,
) {
    if text.is_null() || len == 0 {
        return;
    }
    // SAFETY: The caller lends the comment text for the duration of the scan.
    let text = unsafe { slice::from_raw_parts(text.cast::<u8>(), len) };
    scan_tags(text, |ty, name| {
        let (name, name_len) =
            name.map_or((null(), 0), |name| (name.as_ptr().cast(), name.len()));
        // SAFETY: The slices borrow the live comment and the caller lends the
        // output context to the callback for this scan.
        unsafe { emit(context, ty.as_ptr().cast(), ty.len(), name, name_len) };
    });
}

#[repr(C)]
struct Signature {
    names: *const *const c_char,
    types: *const Type,
    returns: *const Type,
}

#[repr(C)]
struct Input {
    arena: *mut Arena,
    source: *const c_char,
    module: *const c_char,
    registry: *mut TypeRegistry,
}

#[repr(C)]
struct Operations {
    collect_children:
        unsafe extern "C" fn(*mut Arena, RawNode, *mut c_uint) -> *mut RawNode,
    qualify: unsafe extern "C" fn(
        *mut Arena,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    parse_type:
        unsafe extern "C" fn(*mut Arena, *const c_char, *const c_char) -> Type,
    read_signature: unsafe extern "C" fn(*const RegisteredFunc) -> Signature,
    write_signature: unsafe extern "C" fn(*mut RegisteredFunc, Type),
}

unsafe fn copy_to_arena<T: Copy>(arena: *mut Arena, values: &[T]) -> *const T {
    // SAFETY: Native arena storage is aligned and sized for the copied array.
    unsafe {
        let dest: *mut T = cbm_arena_alloc(arena, size_of_val(values)).cast();
        if !dest.is_null() {
            copy_nonoverlapping(values.as_ptr(), dest, values.len());
            mark_written(slice::from_raw_parts(dest, values.len()));
        }
        dest
    }
}

unsafe fn apply_signature(
    input: &Input,
    ops: &Operations,
    function: RawNode,
    comment: RawNode,
) {
    // SAFETY: All nodes, strings, and signature slots belong to this file's live resolver.
    unsafe {
        let arena = input.arena;
        let text = cbm_node_text(arena.cast(), comment, input.source);
        if text.is_null() {
            return;
        }
        let text = CStr::from_ptr(text).to_bytes();
        if text.len() < 4 || !text.starts_with(b"/**") {
            return;
        }

        let mut names = [null(); MAX_PARAMS + 1];
        let mut types = [null(); MAX_PARAMS + 1];
        let mut count = 0;
        let mut returns = null();
        scan_tags(&text[3..], |ty, name| {
            let ty_text =
                cbm_arena_strndup(arena.cast(), ty.as_ptr().cast(), ty.len());
            let ty = (ops.parse_type)(arena, ty_text, input.module);
            if let Some(name) = name {
                if !name.is_empty() && count < MAX_PARAMS {
                    names[count] = cbm_arena_strndup(
                        arena.cast(),
                        name.as_ptr().cast(),
                        name.len(),
                    );
                    types[count] = ty;
                    count += 1;
                }
            } else {
                returns = ty;
            }
        });

        let Some(name) = function.field(c"name") else {
            return;
        };
        let name = cbm_node_text(arena.cast(), name, input.source);
        if name.is_null() {
            return;
        }
        let qn = (ops.qualify)(arena, input.module, name);
        let row = cbm_registry_first_own_func(input.registry, qn);
        if row.is_null() {
            return;
        }
        let mut signature = (ops.read_signature)(row);
        if !returns.is_null() && !cbm_type_is_unknown(returns) {
            signature.returns = copy_to_arena(arena, &[returns, null()]);
        }
        if count > 0 {
            let names = copy_to_arena(arena, &names[..=count]);
            let types = copy_to_arena(arena, &types[..=count]);
            (signature.names, signature.types) =
                if names.is_null() || types.is_null() {
                    (null(), null())
                } else {
                    (names, types)
                };
        }
        let ty = cbm_type_func(
            arena.cast(),
            signature.names,
            signature.types,
            signature.returns,
        );
        (ops.write_signature)(row, ty);
    }
}

/// # Safety
/// The caller lends the live syntax tree, arena, and mutable file registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_apply_jsdoc_signatures(
    input: &Input,
    ops: &Operations,
    root: RawNode,
) {
    // SAFETY: The caller keeps native state and the collected children alive through the pass.
    unsafe {
        let mut count = 0;
        let nodes = (ops.collect_children)(input.arena, root, &mut count);
        if count == 0 {
            return;
        }
        let mut comment = None;
        for &node in slice::from_raw_parts(nodes, count as usize) {
            if node.is(c"comment") {
                comment = Some(node);
            } else if node.is_named()
                && let Some(previous) = comment.take()
                && node.is(c"function_declaration")
            {
                apply_signature(input, ops, node, previous);
            }
        }
    }
}
