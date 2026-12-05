//! Read the Kotlin package and import bindings used by the LSP resolver.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::native_tree::{BorrowedNode, RawNode};

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    pub(crate) fn kotlin_lsp_add_import(
        ctx: *mut c_void,
        local: *const c_char,
        target: *const c_char,
        kind: c_int,
    );
}

pub(crate) const UNKNOWN: c_int = 0;
const WILDCARD: c_int = 4;

fn source_text<'a>(
    node: BorrowedNode<'_>,
    source: &'a [u8],
) -> Option<&'a [u8]> {
    node.text(source)?.split(|&byte| byte == 0).next()
}

fn qualified_name(node: BorrowedNode<'_>, source: &[u8]) -> Option<Vec<u8>> {
    let child = [
        c"qualified_identifier",
        c"simple_identifier",
        c"type_identifier",
        c"identifier",
    ]
    .into_iter()
    .find_map(|kind| node.named_children().find(|child| child.kind() == kind))?;
    let mut name: Vec<u8> = source_text(child, source)?
        .iter()
        .copied()
        .filter(|&byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        .collect();
    name.push(0);
    Some(name)
}

fn alias(text: &[u8]) -> Option<&[u8]> {
    let start = text.windows(4).position(|part| part == b" as ")? + 4;
    let text = &text[start..];
    let start = text
        .iter()
        .position(|&byte| !matches!(byte, b' ' | b'\t'))?;
    let text = &text[start..];
    let len = text
        .iter()
        .take(127)
        .take_while(|&&byte| byte.is_ascii_alphanumeric() || byte == b'_')
        .count();
    (len != 0).then_some(&text[..len])
}

/// # Safety
///
/// The caller supplies a live arena, a node from the matching live tree,
/// and a source buffer that covers the node's byte range.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_parse_package_header(
    arena: *mut c_void,
    source: *const u8,
    len: usize,
    node: &RawNode,
) -> *const c_char {
    if node.is_null() || source.is_null() {
        return c"".as_ptr();
    }
    // SAFETY: The caller supplies the tree, source, and destination arena.
    unsafe {
        let node = BorrowedNode::from_root(node);
        let source = slice::from_raw_parts(source, len);
        let Some(name) = qualified_name(node, source) else {
            return c"".as_ptr();
        };
        cbm_ffi_mark_written(name.as_ptr().cast(), name.len());
        let copied =
            cbm_arena_strndup(arena, name.as_ptr().cast(), name.len() - 1);
        if copied.is_null() {
            c"".as_ptr()
        } else {
            copied
        }
    }
}

/// # Safety
///
/// The caller lends a live Kotlin context, its source buffer, and a node
/// in the corresponding live tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_parse_import_directive(
    ctx: *mut c_void,
    source: *const u8,
    len: usize,
    node: &RawNode,
) {
    if node.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The input belongs to the live tree. The context copies the
    // import strings before returning.
    unsafe {
        let node = BorrowedNode::from_root(node);
        let source = slice::from_raw_parts(source, len);
        let Some(target) = qualified_name(node, source) else {
            return;
        };
        cbm_ffi_mark_written(target.as_ptr().cast(), target.len());
        let target = CStr::from_bytes_with_nul_unchecked(&target);
        let text = source_text(node, source).unwrap_or_default();
        if text.windows(2).any(|part| part == b".*") {
            kotlin_lsp_add_import(ctx, ptr::null(), target.as_ptr(), WILDCARD);
            return;
        }
        if let Some(alias) = alias(text) {
            let mut local = [0u8; 128];
            local[..alias.len()].copy_from_slice(alias);
            cbm_ffi_mark_written(local.as_ptr().cast(), alias.len() + 1);
            kotlin_lsp_add_import(
                ctx,
                local.as_ptr().cast(),
                target.as_ptr(),
                UNKNOWN,
            );
            return;
        }
        let name = target.to_bytes();
        let local = name
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(0, |dot| dot + 1);
        kotlin_lsp_add_import(
            ctx,
            target.as_ptr().add(local),
            target.as_ptr(),
            UNKNOWN,
        );
    }
}
