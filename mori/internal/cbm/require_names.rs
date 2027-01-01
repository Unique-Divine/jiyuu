//! The names that a declaration takes out of `require(…)` or
//! `await import(…)`.

use crate::native_tree::{BorrowedNode as Node, TreeCursor};

/// Whether `node` is `await` or a pair of brackets around an expression.
pub(crate) fn is_wrapper(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"await_expression" | b"parenthesized_expression"
    )
}

/// Whether `node` is a call of `require`, or an `import(…)` that is awaited.
/// The path is not read here.
fn is_require(node: Node<'_>, source: &[u8]) -> bool {
    let (mut node, mut awaited) = (node, false);
    while is_wrapper(node) {
        awaited |= node.kind() == c"await_expression";
        let Some(inner) = node.named_children().next() else {
            return false;
        };
        node = inner;
    }
    node.kind() == c"call_expression"
        && node.field(c"function").is_some_and(|function| {
            awaited && function.kind() == c"import"
                || function.kind() == c"identifier"
                    && function.text(source) == Some(b"require")
        })
}

/// The name in `a = 1`, or the node itself without a default.
fn bare(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind().to_bytes() {
        b"object_assignment_pattern" | b"assignment_pattern" => {
            node.children().next()
        }
        _ => Some(node),
    }
}

/// One entry of an object pattern as the exported and the local name.
/// A rest element, a nested pattern and a computed key give no name.
fn entry(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if node.kind() == c"pair_pattern" {
        let key = node
            .field(c"key")
            .filter(|key| key.kind() == c"property_identifier")?;
        let local = node
            .field(c"value")
            .and_then(bare)
            .filter(|value| value.kind() == c"identifier")?;
        return Some((key, local));
    }
    let name = bare(node).filter(|name| {
        name.kind() == c"shorthand_property_identifier_pattern"
    })?;
    Some((name, name))
}

/// The names that a `variable_declarator` takes out of `require(…)`, each as
/// the exported and the local one: `{ a, b: c } = require(…)` or
/// `c = require(…).b`. Empty for every other declaration.
pub(crate) fn names<'tree>(
    declarator: Node<'tree>,
    source: &[u8],
) -> Vec<(Node<'tree>, Node<'tree>)> {
    let (Some(name), Some(value)) =
        (declarator.field(c"name"), declarator.field(c"value"))
    else {
        return Vec::new();
    };
    if name.kind() == c"object_pattern" && is_require(value, source) {
        return name.named_children().filter_map(entry).collect();
    }
    let member = (name.kind() == c"identifier"
        && value.kind() == c"member_expression")
        .then(|| value.field(c"object"))
        .flatten()
        .filter(|object| is_require(*object, source))
        .and_then(|_| value.field(c"property"));
    member.map(|member| (member, name)).into_iter().collect()
}

/// The name of a function or class that `node` declares, also as the value of
/// a variable.
fn callable<'tree>(node: Node<'tree>) -> Option<Node<'tree>> {
    let declares = match node.kind().to_bytes() {
        b"function_declaration"
        | b"generator_function_declaration"
        | b"class_declaration"
        | b"abstract_class_declaration" => true,
        b"variable_declarator" => node.field(c"value").is_some_and(|value| {
            matches!(
                value.kind().to_bytes(),
                b"arrow_function"
                    | b"function_expression"
                    | b"generator_function"
                    | b"class"
            )
        }),
        _ => false,
    };
    declares.then(|| node.field(c"name")).flatten()
}

/// Visit the name of every function and class below `root`.
pub(crate) fn each_callable(root: Node<'_>, mut visit: impl FnMut(Node<'_>)) {
    each_node(root, |node| {
        if let Some(name) = callable(node) {
            visit(name);
        }
    });
}

/// Visit every declaration below `root` that takes names out of `require(…)` or
/// `await import(…)`. Unlike an `import` statement, they can stand at any depth.
pub(crate) fn each(
    root: Node<'_>,
    source: &[u8],
    mut visit: impl FnMut(Node<'_>, Node<'_>, Node<'_>),
) {
    if !source
        .windows(7)
        .any(|bytes| bytes == b"require" || bytes == b"import(")
    {
        return;
    }
    each_node(root, |node| {
        if node.kind() == c"variable_declarator" {
            for (member, local) in names(node, source) {
                visit(node, member, local);
            }
        }
    });
}

fn each_node(root: Node<'_>, mut visit: impl FnMut(Node<'_>)) {
    // SAFETY: The borrow of `root` keeps its tree live through this walk.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    loop {
        let raw = cursor.node();
        // SAFETY: The cursor and its nodes borrow the live tree.
        visit(unsafe { Node::from_root(&raw) });
        if cursor.first_child() {
            continue;
        }
        while !cursor.next_sibling() {
            if !cursor.parent() {
                return;
            }
        }
    }
}
