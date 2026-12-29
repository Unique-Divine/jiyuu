//! Choose between nodes that share a name.

use crate::snippet_window::response::native::Node;

const LABEL_WEIGHT: i64 = 1_000_000;

fn lines(node: &Node) -> i64 {
    i64::from(node.end_line) - i64::from(node.start_line)
}

/// A callable ranks above a type, and a type above a module or file. Within a
/// rank the longer definition wins, so a body beats its declaration.
fn score(node: &Node) -> i64 {
    let rank = match node.label_text().to_bytes() {
        _ if node.label.is_null() => 0,
        b"Function" | b"Method" => 2,
        b"Module" | b"File" => 0,
        // A C macro next to a definition of the same name loses to it.
        _ if node.qn().count_bytes() > b"#macro".len()
            && node.qn().to_bytes().ends_with(b"#macro") =>
        {
            return LABEL_WEIGHT - 1;
        }
        _ => 1,
    };
    rank * LABEL_WEIGHT + lines(node).max(0)
}

/// The best match, or `None` when the name is ambiguous: two matches share the
/// top score, or two callables have a body. A callable without a body is a
/// stub of the same symbol, such as a TypeScript declaration.
pub(crate) fn pick(nodes: &[Node]) -> Option<&Node> {
    let [first, rest @ ..] = nodes else {
        return None;
    };
    if rest.is_empty() {
        return Some(first);
    }
    let top = nodes.iter().map(score).max()?;
    let mut best = nodes.iter().filter(|node| score(node) == top);
    let bodies = nodes
        .iter()
        .filter(|node| node.is_callable() && lines(node) > 0)
        .count();
    best.next().filter(|_| best.next().is_none() && bodies <= 1)
}
