//! Match environment access keys in the unified extractor's Tree-sitter walk.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::native_tree::RawNode;

#[repr(C)]
struct EnvKey {
    bytes: *const u8,
    len: usize,
}

fn c_string_bytes(text: &[u8]) -> &[u8] {
    // The C extractor matched NUL-terminated copies of the node text.
    text.split(|&byte| byte == 0).next().unwrap_or_default()
}

fn unquote(text: &[u8]) -> &[u8] {
    let start = text
        .iter()
        .position(|&byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(text.len());
    let text = &text[start..];
    match text {
        [quote @ (b'"' | b'\'' | b'`'), inner @ .., end] if quote == end => {
            inner
        }
        _ => text,
    }
}

fn member_key(
    text: &[u8],
    patterns: impl Iterator<Item = &'static [u8]>,
) -> Option<&[u8]> {
    for pattern in patterns {
        let Some(tail) = text.strip_prefix(pattern) else {
            continue;
        };
        if let Some(key) = tail.strip_prefix(b".")
            && !key.is_empty()
            && !key.iter().any(|&byte| matches!(byte, b'.' | b'['))
        {
            return Some(key);
        }
        if let Some(inner) = tail.strip_prefix(b"[")
            && let Some(inner) = inner.strip_suffix(b"]")
        {
            return Some(unquote(inner));
        }
    }
    None
}

fn is_env_name(key: &[u8]) -> bool {
    key.len() >= 2
        && key.iter().any(u8::is_ascii_uppercase)
        && key.iter().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_'
        })
}

/// # Safety
/// C lends a live node, its initialized source bytes, and a static,
/// null-terminated array of non-null C string pointers. The returned key
/// borrows the source and must be copied before the source is released.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_env_key(
    node: *const RawNode,
    source: *const u8,
    source_len: usize,
    mut patterns: *const *const c_char,
    is_call: bool,
) -> EnvKey {
    // SAFETY: C keeps the node, tree, source, and pattern list valid.
    let key = (|| unsafe {
        let node = *node;
        let source = std::slice::from_raw_parts(source, source_len);
        let text = |node: RawNode| node.text(source).map(c_string_bytes);
        let mut patterns = std::iter::from_fn(|| {
            let pattern = *patterns;
            if pattern.is_null() {
                return None;
            }
            patterns = patterns.add(1);
            Some(CStr::from_ptr(pattern).to_bytes())
        });
        if is_call {
            let function = text(node.field(c"function")?)?;
            if !patterns.any(|pattern| function == pattern) {
                return None;
            }
            let argument =
                node.field(c"arguments")?.indexed_children().find(|child| {
                    !matches!(child.kind().to_bytes(), b"(" | b")" | b",")
                })?;
            text(argument).map(unquote)
        } else {
            member_key(text(node)?, patterns)
        }
    })();
    match key.filter(|key| is_env_name(key)) {
        Some(key) => EnvKey {
            bytes: key.as_ptr(),
            len: key.len(),
        },
        None => EnvKey {
            bytes: ptr::null(),
            len: 0,
        },
    }
}
