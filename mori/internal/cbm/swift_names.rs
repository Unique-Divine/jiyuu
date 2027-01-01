//! Find the local names of Swift code and where each one is in scope.

use std::ffi::c_void;

use crate::native_tree::{BorrowedNode, RawNode};

type StoreName = unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, u32);

fn is_name(node: BorrowedNode<'_>) -> bool {
    node.kind() == c"simple_identifier"
}

fn end(node: BorrowedNode<'_>) -> usize {
    node.range().end
}

/// The name that a pattern without parts binds: `put` in `let (put, n)` and `.some(let put)`.
fn pattern_name(pattern: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    pattern.field(c"bound_identifier").or_else(|| {
        let mut parts = pattern.children();
        parts
            .next()
            .filter(|&part| is_name(part) && parts.next().is_none())
    })
}

/// The statement around a pattern that binds names, and the outermost pattern. A pattern
/// without `let` or `var` only compares, except in a declaration and in `for`.
fn pattern_owner(
    mut pattern: BorrowedNode<'_>,
) -> Option<(BorrowedNode<'_>, BorrowedNode<'_>)> {
    let mut binds = false;
    loop {
        binds |= pattern
            .children()
            .any(|part| part.kind() == c"value_binding_pattern");
        let owner = pattern.parent()?;
        if owner.kind() != c"pattern" {
            binds |= matches!(
                owner.kind().to_bytes(),
                b"property_declaration" | b"for_statement"
            );
            return binds.then_some((owner, pattern));
        }
        pattern = owner;
    }
}

/// The end of the value that a condition gives to its name: `b` in `if let a = b, c`. Without
/// a value, the end of the name.
fn condition_end(statement: BorrowedNode<'_>, name: BorrowedNode<'_>) -> usize {
    let mut rest = statement
        .children()
        .skip_while(|&child| !child.same_as(name))
        .skip(1)
        .skip_while(|child| child.kind() == c"type_annotation");
    match rest.next() {
        Some(child) if child.kind() == c"=" => {
            rest.next().map_or(end(name), end)
        }
        _ => end(name),
    }
}

/// Where a name is in scope that a condition, a loop or a case binds.
fn statement_scope(
    statement: BorrowedNode<'_>,
    bound: BorrowedNode<'_>,
) -> Option<(usize, usize)> {
    let start = match statement.field(c"collection") {
        Some(collection) => end(collection),
        None => condition_end(statement, bound),
    };
    // The names of `guard` live on after it. Those of `if` end before its `else`.
    let scope = if statement.kind() == c"guard_statement" {
        statement.parent()?
    } else {
        statement
            .children()
            .take_while(|child| child.kind() != c"else")
            .find(|child| child.kind() == c"statements")?
    };
    Some((start, end(scope)))
}

fn closure_end(mut node: BorrowedNode<'_>) -> Option<usize> {
    while node.kind() != c"lambda_literal" {
        node = node.parent()?;
    }
    Some(end(node))
}

/// Whether a declaration is inside a function body or another block, not in a class or at the
/// top of the file.
fn local_block(declaration: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    declaration
        .parent()
        .filter(|block| block.kind() == c"statements")
}

fn local_names(
    node: BorrowedNode<'_>,
    source: &[u8],
    mut store: impl FnMut(&[u8], usize, usize),
) {
    let mut put = |name: BorrowedNode<'_>, scope: Option<(usize, usize)>| {
        if let (Some(name), Some((start, end))) = (name.text(source), scope) {
            store(name, start, end);
        }
    };
    let own_name = || node.field(c"name").filter(|&name| is_name(name));
    match node.kind().to_bytes() {
        b"pattern" => {
            let Some(name) = pattern_name(node) else {
                return;
            };
            let Some((mut owner, mut bound)) = pattern_owner(node) else {
                return;
            };
            if owner.kind() == c"property_declaration" {
                let scope =
                    local_block(owner).map(|block| (end(owner), end(block)));
                return put(name, scope);
            }
            if owner.kind() == c"switch_pattern" {
                bound = owner;
                let Some(entry) = owner.parent() else { return };
                owner = entry;
            }
            put(name, statement_scope(owner, bound));
        }
        b"if_statement" | b"guard_statement" | b"while_statement" => {
            for (name, field) in node.child_fields() {
                if field == Some(c"bound_identifier") {
                    put(name, statement_scope(node, name));
                }
            }
        }
        b"parameter" => {
            if let (Some(name), Some(function)) = (own_name(), node.parent()) {
                put(name, Some((end(node), end(function))));
            }
        }
        b"lambda_parameter" => {
            if let Some(name) = own_name() {
                put(name, closure_end(node).map(|close| (end(node), close)));
            }
        }
        // `[put]` captures the name that is in scope outside anyway.
        b"capture_list_item" if node.field(c"value").is_some() => {
            if let Some(name) = own_name() {
                put(name, closure_end(node).map(|close| (end(node), close)));
            }
        }
        // A local function can be called before its declaration.
        b"function_declaration" => {
            if let (Some(name), Some(block)) = (own_name(), local_block(node)) {
                put(name, Some((block.range().start, end(block))));
            }
        }
        _ => {}
    }
}

/// # Safety
/// C lends a live Swift node and its source. The sink copies a name that it keeps, and uses
/// only the supplied context.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_swift_names(
    node: &RawNode,
    source: *const u8,
    source_len: usize,
    context: *mut c_void,
    store: StoreName,
) {
    // SAFETY: C keeps the node, tree and source live during the call.
    let node = unsafe { BorrowedNode::from_root(node) };
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    local_names(node, source, |name, start, end| {
        // SAFETY: The name is a span of the source.
        unsafe {
            store(context, name.as_ptr(), name.len(), start as u32, end as u32);
        }
    });
}
