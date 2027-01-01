//! The names that a CommonJS declaration takes out of `require(…)`.

use crate::native_tree::{BorrowedNode as Node, TreeCursor};

/// Whether `node` is a call of `require`. The path is not read here.
fn is_require(node: Node<'_>, source: &[u8]) -> bool {
    node.kind() == c"call_expression"
        && node.field(c"function").is_some_and(|function| {
            function.kind() == c"identifier"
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

/// Visit every declaration below `root` that takes names out of `require(…)`.
/// Unlike `import`, `require(…)` can stand at any depth.
pub(crate) fn each(
    root: Node<'_>,
    source: &[u8],
    mut visit: impl FnMut(Node<'_>, Node<'_>, Node<'_>),
) {
    if !source.windows(8).any(|bytes| bytes == b"require(") {
        return;
    }
    // SAFETY: The borrow of `root` keeps its tree live through this walk.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    loop {
        let raw = cursor.node();
        // SAFETY: The cursor and its nodes borrow the live tree.
        let node = unsafe { Node::from_root(&raw) };
        if node.kind() == c"variable_declarator" {
            for (member, local) in names(node, source) {
                visit(node, member, local);
            }
        }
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
