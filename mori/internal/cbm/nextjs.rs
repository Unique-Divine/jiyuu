//! Attach App Router paths to existing JavaScript and TypeScript definitions.

use std::ffi::{CStr, c_char, c_void};

use crate::native_tree::{BorrowedNode, RawNode};

const PATH_LIMIT: usize = 256;

fn route_path(file: &[u8]) -> Option<Vec<u8>> {
    let relative = file
        .strip_prefix(b"app/")
        .or_else(|| file.strip_prefix(b"src/app/"))?;
    let mut segments = relative.split(|&byte| byte == b'/');
    if !matches!(segments.next_back()?, b"route.ts" | b"route.js") {
        return None;
    }
    // The C walk stops at the last slash, even if a repeated slash put the
    // start of its next segment at that boundary.
    if segments.clone().next_back() == Some(b"") {
        segments.next_back();
    }
    let mut path = Vec::new();
    for segment in segments {
        match segment.first()? {
            b'_' | b'@' => return None,
            b'(' => {
                let group = segment[1..].strip_suffix(b")")?;
                if group.is_empty()
                    || group[0] == b'.'
                    || group.iter().any(|byte| matches!(byte, b'(' | b')'))
                {
                    return None;
                }
            }
            b'[' => {
                let name = segment[1..].strip_suffix(b"]")?;
                let (marker, name) = match name.strip_prefix(b"...") {
                    Some(rest) => (b'*', rest),
                    None => (b':', name),
                };
                if name.is_empty()
                    || name.iter().any(|byte| matches!(byte, b'[' | b']' | b'.'))
                    || path.len() + 2 + name.len() >= PATH_LIMIT
                {
                    return None;
                }
                path.extend([b'/', marker]);
                path.extend_from_slice(name);
            }
            _ => {
                if segment.iter().any(|byte| matches!(byte, b'[' | b']'))
                    || path.len() + 1 + segment.len() >= PATH_LIMIT
                {
                    return None;
                }
                path.push(b'/');
                path.extend_from_slice(segment);
            }
        }
    }
    if path.is_empty() {
        path.push(b'/');
    }
    Some(path)
}

fn name_text<'source>(
    node: BorrowedNode<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    node.text(source)?.split(|&byte| byte == 0).next()
}

fn visit_declaration(
    declaration: BorrowedNode<'_>,
    source: &[u8],
    wanted: Option<&[u8]>,
    mut emit: impl FnMut(&[u8], u32, u32),
) {
    let mut visit = |node: BorrowedNode<'_>, name: BorrowedNode<'_>| {
        if let Some(method) = name_text(name, source)
            && wanted.is_none_or(|wanted| wanted == method)
            && matches!(
                method,
                b"GET"
                    | b"POST"
                    | b"PUT"
                    | b"PATCH"
                    | b"DELETE"
                    | b"HEAD"
                    | b"OPTIONS"
            )
        {
            let (first, last) = node.rows();
            emit(method, first + 1, last + 1);
        }
    };
    match declaration.kind().to_bytes() {
        b"function_declaration" => {
            if let Some(name) = declaration.field(c"name") {
                visit(declaration, name);
            }
        }
        b"lexical_declaration" | b"variable_declaration" => {
            for node in declaration
                .named_children()
                .filter(|node| node.kind() == c"variable_declarator")
            {
                if let Some(name) = node
                    .field(c"name")
                    .filter(|name| name.kind() == c"identifier")
                    && node
                        .field(c"value")
                        .is_some_and(|value| value.kind() == c"arrow_function")
                {
                    visit(node, name);
                }
            }
        }
        _ => {}
    }
}

type StoreRoute = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    usize,
    *const u8,
    usize,
    u32,
    u32,
);

/// # Safety
/// The caller lends a live parse tree, its source, and a NUL-terminated path.
/// The callback must copy any bytes it keeps and use only the supplied context.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_nextjs_routes(
    root: *const RawNode,
    source: *const u8,
    source_len: usize,
    file: *const c_char,
    context: *mut c_void,
    store_route: StoreRoute,
) {
    // SAFETY: The path and its terminator are live for this call.
    let file = unsafe { CStr::from_ptr(file) };
    let Some(path) = route_path(file.to_bytes()) else {
        return;
    };
    // SAFETY: The initial node and source borrow the caller's live parse.
    let root = unsafe { BorrowedNode::from_root(&*root) };
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    let emit = |method: &[u8], first, last| {
        // SAFETY: The callback receives valid byte spans for its duration.
        unsafe {
            store_route(
                context,
                path.as_ptr(),
                path.len(),
                method.as_ptr(),
                method.len(),
                first,
                last,
            )
        };
    };
    for export in root
        .named_children()
        .filter(|node| node.kind() == c"export_statement")
    {
        if export.field(c"source").is_some()
            || export.unnamed_children().any(|child| {
                matches!(child.kind().to_bytes(), b"default" | b"type")
            })
        {
            continue;
        }
        if let Some(declaration) = export.field(c"declaration") {
            visit_declaration(declaration, source, None, emit);
            continue;
        }
        for clause in export
            .named_children()
            .filter(|node| node.kind() == c"export_clause")
        {
            for specifier in clause
                .named_children()
                .filter(|node| node.kind() == c"export_specifier")
            {
                if specifier.field(c"alias").is_some()
                    || specifier.unnamed_children().any(|child| {
                        matches!(child.kind().to_bytes(), b"type" | b"typeof")
                    })
                {
                    continue;
                }
                if let Some(name) = specifier
                    .field(c"name")
                    .filter(|name| name.kind() == c"identifier")
                    && let Some(wanted) = name_text(name, source)
                {
                    for declaration in root.named_children() {
                        visit_declaration(
                            declaration,
                            source,
                            Some(wanted),
                            emit,
                        );
                    }
                }
            }
        }
    }
}
