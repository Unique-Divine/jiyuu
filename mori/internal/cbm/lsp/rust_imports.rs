//! Collect the Rust resolver's ordered use aliases and glob imports.

use std::ffi::{CString, c_char, c_int, c_void};
use std::slice;

use crate::ffi_output;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::rust_path::{cbm_rust_path_normalize, leaf};

unsafe extern "C" {
    fn rust_lsp_add_use(
        ctx: *mut c_void,
        local: *const c_char,
        path: *const c_char,
    );
    fn rust_lsp_add_glob(ctx: *mut c_void, module: *const c_char);
}

fn skip_spaces(mut text: &[u8]) -> &[u8] {
    while let Some(rest) = text.strip_prefix(b" ") {
        text = rest;
    }
    text
}

fn split_alias(text: &[u8]) -> (&[u8], &[u8]) {
    if let Some(index) = text.windows(4).position(|part| part == b" as ") {
        (&text[..index], skip_spaces(&text[index + 4..]))
    } else {
        (text, leaf(text))
    }
}

/// # Safety
/// The caller lends a live context and arena. The names contain no NUL.
unsafe fn add_use(ctx: *mut c_void, alias: &[u8], target: &[u8]) {
    let alias = CString::new(alias).expect("alias comes from C string text");
    let target = CString::new(target).expect("target comes from C string text");
    // SAFETY: The context copies both names before the C strings are dropped.
    unsafe {
        rust_lsp_add_use(
            ctx,
            ffi_output::c_str(&alias),
            ffi_output::c_str(&target),
        );
    }
}

/// # Safety
/// The context owns the live arena and copies entries as they are added.
unsafe fn collect_declaration(
    ctx: *mut c_void,
    arena: *mut c_void,
    text: &[u8],
) {
    // The C collector reads the raw declaration up to its first NUL byte.
    let end = text
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(text.len());
    let text = &text[..end];
    let text = text.strip_prefix(b"use ").unwrap_or(text);
    let text = skip_spaces(text.strip_suffix(b";").unwrap_or(text));

    if let Some(module) = text.strip_suffix(b"::*") {
        let module =
            CString::new(module).expect("module comes from C string text");
        // SAFETY: The normalized result lives in the arena or borrows module.
        unsafe {
            let module =
                cbm_rust_path_normalize(arena, ffi_output::c_str(&module));
            rust_lsp_add_glob(ctx, module);
        }
    } else if let Some(list) = text.strip_suffix(b"}") {
        let Some(open) = list.iter().position(|&byte| byte == b'{') else {
            return;
        };
        let mut prefix = &list[..open];
        while let Some(rest) = prefix.strip_suffix(b"::") {
            prefix = rest;
        }
        for item in list[open + 1..].split(|&byte| byte == b',') {
            let item = skip_spaces(item);
            let Some(last) = item.iter().rposition(|&byte| byte != b' ') else {
                continue;
            };
            let (path, alias) = split_alias(&item[..=last]);
            // SAFETY: The names borrow NUL-free declaration text.
            unsafe {
                if path == b"self" {
                    add_use(ctx, alias, prefix);
                } else {
                    let mut target =
                        Vec::with_capacity(prefix.len() + 2 + path.len());
                    target.extend_from_slice(prefix);
                    target.extend_from_slice(b"::");
                    target.extend_from_slice(path);
                    add_use(ctx, alias, &target);
                }
            }
        }
    } else {
        let (path, alias) = split_alias(text);
        // SAFETY: The names borrow NUL-free declaration text.
        unsafe { add_use(ctx, alias, path) };
    }
}

/// # Safety
/// The caller lends a live resolver context, its arena and source buffer,
/// and a root node borrowed from the matching live tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_collect_uses(
    ctx: *mut c_void,
    arena: *mut c_void,
    source: *const u8,
    len: c_int,
    root: &RawNode,
) {
    let Ok(len) = usize::try_from(len) else {
        return;
    };
    if root.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The tree and source are borrowed for this call.
    let (root, source) = unsafe {
        (
            BorrowedNode::from_root(root),
            slice::from_raw_parts(source, len),
        )
    };
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind().to_bytes() {
            b"use_declaration" => {
                if let Some(text) = node.text(source) {
                    // SAFETY: The context and its arena are live.
                    unsafe { collect_declaration(ctx, arena, text) };
                }
            }
            // Push in source order so the stack visits siblings in reverse.
            b"mod_item" | b"source_file" | b"declaration_list" => {
                pending.extend(node.children());
            }
            _ => {}
        }
    }
}
