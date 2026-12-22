//! Circular call dependencies: the strongly connected components of the call
//! graph with more than one member.

/// Components listed in one report. The total counts all of them.
const MAX_CYCLES: usize = 100;

pub(super) struct Cycles {
    pub(super) total: usize,
    /// Member node IDs in ascending order.
    pub(super) shown: Vec<Vec<i64>>,
}

const UNVISITED: usize = usize::MAX;

/// Row starts and columns of the edges, by vertex index.
struct Graph {
    heads: Vec<usize>,
    targets: Vec<usize>,
}

impl Graph {
    fn new(ids: &[i64], sources: &[i64], targets: &[i64]) -> Self {
        let index = |id: &i64| ids.binary_search(id).expect("id of an edge");
        let mut heads = vec![0; ids.len() + 1];
        for source in sources {
            heads[index(source) + 1] += 1;
        }
        for vertex in 0..ids.len() {
            heads[vertex + 1] += heads[vertex];
        }
        let mut next = heads.clone();
        let mut columns = vec![0; targets.len()];
        for (source, target) in sources.iter().zip(targets) {
            let slot = &mut next[index(source)];
            columns[*slot] = index(target);
            *slot += 1;
        }
        Self {
            heads,
            targets: columns,
        }
    }

    /// Tarjan's algorithm with its own stack, because recursion overflows on
    /// a large graph. Returns the component of each vertex and the number of
    /// components. Components are numbered as they complete.
    fn components(&self) -> (Vec<usize>, usize) {
        let vertices = self.heads.len() - 1;
        let mut component = vec![UNVISITED; vertices];
        let mut index = vec![UNVISITED; vertices];
        let mut low = vec![0; vertices];
        let mut open = Vec::new();
        let mut path: Vec<(usize, usize)> = Vec::new();
        let (mut visited, mut count) = (0, 0);
        for start in 0..vertices {
            if index[start] != UNVISITED {
                continue;
            }
            path.push((start, self.heads[start]));
            while let Some((vertex, edge)) = path.last_mut() {
                let vertex = *vertex;
                if index[vertex] == UNVISITED {
                    index[vertex] = visited;
                    low[vertex] = visited;
                    visited += 1;
                    open.push(vertex);
                }
                if *edge < self.heads[vertex + 1] {
                    let target = self.targets[*edge];
                    *edge += 1;
                    if index[target] == UNVISITED {
                        path.push((target, self.heads[target]));
                    } else if component[target] == UNVISITED {
                        low[vertex] = low[vertex].min(index[target]);
                    }
                    continue;
                }
                if low[vertex] == index[vertex] {
                    while let Some(member) = open.pop() {
                        component[member] = count;
                        if member == vertex {
                            break;
                        }
                    }
                    count += 1;
                }
                path.pop();
                if let Some((parent, _)) = path.last() {
                    low[*parent] = low[*parent].min(low[vertex]);
                }
            }
        }
        (component, count)
    }
}

impl Cycles {
    /// `sources[i]` calls `targets[i]`.
    pub(super) fn find(sources: &[i64], targets: &[i64]) -> Self {
        let mut ids = [sources, targets].concat();
        ids.sort_unstable();
        ids.dedup();
        let (component, count) = Graph::new(&ids, sources, targets).components();
        let mut members = vec![Vec::new(); count];
        for (id, component) in ids.iter().zip(component) {
            members[component].push(*id);
        }
        members.retain(|members| members.len() > 1);
        let total = members.len();
        members.truncate(MAX_CYCLES);
        Self {
            total,
            shown: members,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(edges: &[(i64, i64)]) -> Cycles {
        let (sources, targets): (Vec<_>, Vec<_>) = edges.iter().copied().unzip();
        Cycles::find(&sources, &targets)
    }

    #[test]
    fn components_are_listed_as_they_complete() {
        // 1 calls into cycle 7-8, which completes before cycle 1-2-3.
        let cycles =
            find(&[(1, 2), (1, 7), (2, 3), (3, 1), (7, 8), (8, 7), (9, 9)]);
        assert_eq!(cycles.total, 2);
        assert_eq!(cycles.shown, [vec![7, 8], vec![1, 2, 3]]);
    }

    #[test]
    fn a_graph_without_cycles_or_edges_has_none() {
        assert_eq!(find(&[]).total, 0);
        assert_eq!(find(&[(1, 2), (2, 3), (1, 3), (4, 4)]).total, 0);
    }

    #[test]
    fn a_long_chain_does_not_recurse_and_the_total_passes_the_limit() {
        let chain: Vec<_> = (0..200_000).map(|id| (id, id + 1)).collect();
        assert_eq!(find(&chain).total, 0);
        let pairs: Vec<_> = (0..150)
            .flat_map(|n| [(2 * n, 2 * n + 1), (2 * n + 1, 2 * n)])
            .collect();
        let cycles = find(&pairs);
        assert_eq!((cycles.total, cycles.shown.len()), (150, MAX_CYCLES));
    }
}
