//! Extract textual type references during the unified Tree-sitter walk.

use std::ffi::{c_int, c_void};

use crate::lang_specs::lang;
use crate::native_tree::{BorrowedNode, RawNode};

fn is_builtin(name: &[u8]) -> bool {
    name.len() <= 1
        || matches!(
            name,
            b"int"
                | b"string"
                | b"bool"
                | b"float"
                | b"float32"
                | b"float64"
                | b"int8"
                | b"int16"
                | b"int32"
                | b"int64"
                | b"uint"
                | b"uint8"
                | b"uint16"
                | b"uint32"
                | b"uint64"
                | b"uintptr"
                | b"byte"
                | b"rune"
                | b"void"
                | b"char"
                | b"double"
                | b"long"
                | b"short"
                | b"unsigned"
                | b"error"
                | b"any"
                | b"interface"
                | b"object"
                | b"Object"
                | b"None"
                | b"nil"
                | b"null"
                | b"undefined"
                | b"number"
                | b"boolean"
                | b"str"
                | b"dict"
                | b"list"
                | b"tuple"
                | b"set"
                | b"complex128"
                | b"complex64"
        )
}

fn clean_type_name(name: &[u8]) -> &[u8] {
    let Some(start) = name
        .iter()
        .position(|byte| !matches!(byte, b'*' | b'&' | b'?' | b'[' | b']'))
    else {
        return &[];
    };
    let name = &name[start..];
    if let Some(end) = name.iter().position(|byte| matches!(byte, b'<' | b'[')) {
        return &name[..end];
    }
    name.strip_suffix(b"?").unwrap_or(name)
}

fn c_text<'source>(
    node: BorrowedNode<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    node.text(source)?.split(|&byte| byte == 0).next()
}

fn type_text<'source>(
    mut node: BorrowedNode<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    for _ in 0..8 {
        match node.kind().to_bytes() {
            b"type_identifier" | b"identifier" | b"simple_identifier"
            | b"name" => {
                return c_text(node, source);
            }
            b"generic_type" | b"parameterized_type" => {
                if let Some(head) = node.indexed_children().next() {
                    return c_text(head, source);
                }
            }
            b"pointer_type" | b"reference_type" | b"slice_type"
            | b"array_type" => {
                if let Some(inner) =
                    node.field(c"element").or_else(|| node.field(c"type"))
                {
                    node = inner;
                    continue;
                }
            }
            _ => {}
        }
        break;
    }
    c_text(node, source).map(clean_type_name)
}

fn signature(
    node: BorrowedNode<'_>,
    source: &[u8],
    mut emit: impl FnMut(Option<&[u8]>),
) {
    if let Some(parameters) = node.field(c"parameters") {
        for param in parameters.indexed_children() {
            emit(
                param
                    .field(c"type")
                    .and_then(|kind| type_text(kind, source)),
            );
        }
    }
    let result = [c"result", c"return_type", c"type"]
        .into_iter()
        .find_map(|field| node.field(field));
    emit(result.and_then(|kind| type_text(kind, source)));
}

fn body(
    node: BorrowedNode<'_>,
    source: &[u8],
    language: c_int,
    mut emit: impl FnMut(Option<&[u8]>),
) {
    if !matches!(
        language,
        lang::GO
            | lang::TYPESCRIPT
            | lang::TSX
            | lang::ARKTS
            | lang::JAVA
            | lang::PYTHON
            | lang::RUST
    ) {
        return;
    }
    let field = || node.field(c"type").and_then(|kind| type_text(kind, source));
    match (language, node.kind().to_bytes()) {
        (
            lang::GO,
            b"var_spec"
            | b"type_assertion"
            | b"type_conversion_expression"
            | b"composite_literal",
        )
        | (
            lang::TYPESCRIPT | lang::TSX | lang::ARKTS,
            b"as_expression" | b"satisfies_expression",
        )
        | (lang::JAVA, b"local_variable_declaration" | b"cast_expression")
        | (lang::RUST, b"let_declaration" | b"type_cast_expression") => {
            emit(field())
        }
        (lang::TYPESCRIPT | lang::TSX | lang::ARKTS, b"type_arguments") => {
            for child in node.indexed_children() {
                if matches!(
                    child.kind().to_bytes(),
                    b"type_identifier" | b"identifier"
                ) {
                    emit(c_text(child, source));
                }
            }
        }
        (lang::TYPESCRIPT | lang::TSX | lang::ARKTS, b"variable_declarator") => {
            for annotation in node
                .indexed_children()
                .filter(|child| child.kind() == c"type_annotation")
            {
                emit(
                    annotation
                        .indexed_children()
                        .next_back()
                        .and_then(|kind| type_text(kind, source)),
                );
            }
        }
        (lang::JAVA, b"generic_type") => {
            for arguments in node
                .indexed_children()
                .filter(|child| child.kind() == c"type_arguments")
            {
                for argument in arguments
                    .indexed_children()
                    .filter(|child| child.kind() == c"type_identifier")
                {
                    emit(c_text(argument, source));
                }
            }
        }
        (lang::PYTHON, b"assignment") => {
            emit(node.field(c"type").and_then(|kind| c_text(kind, source)));
        }
        _ => {}
    }
}

type StoreTypeRef = unsafe extern "C" fn(*mut c_void, *const u8, usize);

/// # Safety
/// C lends the current live node and its initialized source. The sink must
/// copy any name it keeps and use only the supplied context.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_type_refs(
    node: *const RawNode,
    source: *const u8,
    source_len: usize,
    language: c_int,
    is_signature: bool,
    context: *mut c_void,
    store: StoreTypeRef,
) {
    // SAFETY: C keeps the node, tree and source live during the call.
    let node = unsafe { BorrowedNode::from_root(&*node) };
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    let emit = |name: Option<&[u8]>| {
        if let Some(name) =
            name.map(clean_type_name).filter(|name| !is_builtin(name))
        {
            // SAFETY: The source span stays live throughout the callback.
            unsafe { store(context, name.as_ptr(), name.len()) };
        }
    };
    if is_signature {
        signature(node, source, emit);
    } else {
        body(node, source, language, emit);
    }
}
