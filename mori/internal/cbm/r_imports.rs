use std::ffi::{c_char, c_void};

use crate::native_imports::{Emit, Import, c_string_bytes, strip_quotes};
use crate::native_tree::{BorrowedNode as Node, RawNode};

fn module_path(text: &[u8]) -> Option<&[u8]> {
    let text = strip_quotes(text);
    let mut path = text.split(|&byte| byte == b'[').next()?;
    while let [rest @ .., b' ' | b'\t' | b'\n'] = path {
        path = rest;
    }
    (!path.is_empty()).then_some(path)
}

fn collect_call<'source>(
    call: Node<'_>,
    source: &'source [u8],
    emit: &mut impl FnMut(Import<'source>),
) {
    let (Some(function), Some(args)) =
        (call.field(c"function"), call.field(c"arguments"))
    else {
        return;
    };
    let all_args = match function.kind().to_bytes() {
        b"namespace_operator"
            if function
                .field(c"lhs")
                .and_then(|lhs| lhs.text(source))
                .map(c_string_bytes)
                == Some(b"box")
                && function
                    .field(c"rhs")
                    .and_then(|rhs| rhs.text(source))
                    .map(c_string_bytes)
                    == Some(b"use") =>
        {
            true
        }
        b"identifier"
            if matches!(
                function.text(source).map(c_string_bytes),
                Some(
                    b"library"
                        | b"require"
                        | b"requireNamespace"
                        | b"loadNamespace"
                        | b"source"
                )
            ) =>
        {
            false
        }
        _ => return,
    };

    for arg in args
        .named_children()
        .filter(|arg| arg.kind() == c"argument")
    {
        if let Some(path) = arg
            .field(c"value")
            .and_then(|value| value.text(source))
            .and_then(module_path)
        {
            emit(Import::module(path));
        }
        if !all_args {
            break;
        }
    }
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_r_extract_imports(
    root: RawNode,
    source: *const c_char,
    source_len: usize,
    context: *mut c_void,
    emit: Emit,
) {
    if root.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The source and root borrow the caller's live file and tree.
    let source =
        unsafe { std::slice::from_raw_parts(source.cast(), source_len) };
    let root = unsafe { Node::from_root(&root) };
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == c"call" {
            collect_call(node, source, &mut |row| {
                // SAFETY: The synchronous sink copies the row into the live result arena.
                unsafe { row.emit(context, emit) };
            });
        }
        let next = pending.len();
        pending.extend(node.named_children());
        pending[next..].reverse();
    }
}
