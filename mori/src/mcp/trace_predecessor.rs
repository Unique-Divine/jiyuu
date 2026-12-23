//! Select the captured edge that precedes each visible trace hop.

use std::collections::{HashMap, HashSet};

pub(crate) struct Edge<'a> {
    pub(crate) source_id: i64,
    pub(crate) target_id: i64,
    pub(crate) kind: &'a [u8],
}

impl Edge<'_> {
    fn endpoints(&self, inbound: bool) -> (i64, i64) {
        if inbound {
            (self.target_id, self.source_id)
        } else {
            (self.source_id, self.target_id)
        }
    }
}

/// The index of the edge that leads to each `(node ID, distance)` row from
/// the row before it on a shortest path. The captured edges are the whole
/// subgraph, so many of them point sideways or back to a root. The smallest
/// `(node ID, type)` wins, and the first captured edge wins an exact tie.
/// Node IDs are distinct.
pub(crate) fn project(
    inbound: bool,
    roots: &[i64],
    hops: &[(i64, i32)],
    edges: &[Edge],
) -> Vec<Option<usize>> {
    let roots: HashSet<_> = roots.iter().copied().collect();
    let rows: HashMap<_, _> = hops
        .iter()
        .enumerate()
        .map(|(index, &(id, hop))| (id, (index, hop)))
        .collect();
    let mut previous = vec![None; hops.len()];
    for (edge_index, edge) in edges.iter().enumerate() {
        let (before, after) = edge.endpoints(inbound);
        let Some(&(index, hop)) = rows.get(&after) else {
            continue;
        };
        let connects = if hop == 1 {
            roots.contains(&before)
        } else {
            rows.get(&before)
                .is_some_and(|&(_, distance)| distance == hop - 1)
        };
        let key = |edge: &Edge<'_>| edge.endpoints(inbound).0;
        let wins = previous[index].is_none_or(|best: usize| {
            let best = &edges[best];
            (before, edge.kind) < (key(best), best.kind)
        });
        if connects && wins {
            previous[index] = Some(edge_index);
        }
    }
    previous
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_only_previous_visible_hops_and_preserves_capture_order_on_ties()
    {
        let roots = [10, 11];
        let hops = [(21, 1), (20, 1), (30, 2), (10, 3), (40, 2)];
        for inbound in [false, true] {
            let edges = [
                (11, 20, "CALLS"),
                (10, 20, "Z"),
                (10, 20, "A"),
                (10, 20, "A"),
                (10, 21, "CALLS"),
                (21, 30, "A"),
                (20, 30, "CALLS"),
                (30, 10, "CALLS"), // return to the root at hop 3
                (30, 40, "CALLS"), // sideways, never a predecessor
                (99, 40, "CALLS"), // hidden or missing predecessor
            ]
            .map(|(before, after, kind)| {
                let (source_id, target_id) = if inbound {
                    (after, before)
                } else {
                    (before, after)
                };
                Edge {
                    source_id,
                    target_id,
                    kind: kind.as_bytes(),
                }
            });
            assert_eq!(
                project(inbound, &roots, &hops, &edges),
                [Some(4), Some(2), Some(6), Some(7), None]
            );
        }
    }
}
