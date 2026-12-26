use super::*;
use std::collections::VecDeque;

impl Graph<'_> {
    // Iterative Kosaraju, preserving the loaded edge order in both directions.
    pub(super) fn scc(
        &self,
        n: usize,
        pairs: impl Iterator<Item = (usize, usize)>,
        active: impl Fn(usize) -> bool,
    ) -> Result<Vec<Vec<usize>>> {
        let mut forward = vec![Vec::new(); n];
        let mut reverse = vec![Vec::new(); n];
        for (a, b) in pairs {
            forward[a].push(b);
            reverse[b].push(a);
        }
        let mut seen = vec![false; n];
        let mut order = Vec::new();
        let mut dfs = Vec::new();
        for root in 0..n {
            if !active(root) || seen[root] {
                continue;
            }
            dfs.push((root, 0));
            seen[root] = true;
            while let Some((node, cursor)) = dfs.last_mut() {
                self.check()?;
                if let Some(&next) = forward[*node].get(*cursor) {
                    *cursor += 1;
                    if !seen[next] {
                        seen[next] = true;
                        dfs.push((next, 0));
                    }
                } else {
                    order.push(*node);
                    dfs.pop();
                }
            }
        }
        seen.fill(false);
        let mut groups = Vec::new();
        let mut stack = Vec::new();
        for root in order.into_iter().rev() {
            if seen[root] {
                continue;
            }
            stack.push(root);
            seen[root] = true;
            let mut members = Vec::new();
            while let Some(v) = stack.pop() {
                self.check()?;
                members.push(v);
                for &next in &reverse[v] {
                    if !seen[next] {
                        seen[next] = true;
                        stack.push(next);
                    }
                }
            }
            if members.len() > 1 || reverse[root].contains(&root) {
                groups.push(members);
            }
        }
        Ok(groups)
    }

    pub(super) fn cycles(
        &self,
        deps: &[Dependency],
    ) -> Result<(Vec<Value>, usize)> {
        let mut cycles = Vec::new();
        let mut omitted = 0;
        for members in self.scc(
            self.components.len(),
            deps.iter().map(|d| (d.source as usize, d.target as usize)),
            |_| true,
        )? {
            if members.iter().any(|&i| self.components[i].displayed < 0) {
                omitted += 1;
                continue;
            }
            let ids: Vec<_> = members
                .into_iter()
                .map(|i| self.component_id(i as i32))
                .collect();
            cycles.push(json!({"component_ids": ids}));
        }
        Ok((cycles, omitted))
    }

    pub(super) fn path(
        &self,
        entry: usize,
        chain: impl Iterator<Item = usize>,
    ) -> Value {
        let mut nodes = vec![self.symbol(entry)];
        let mut edges = Vec::new();
        for i in chain {
            nodes.push(self.symbol(self.edges[i].target as usize));
            edges.push(self.edge(i, false));
        }
        json!({"entrypoint_id": self.nodes[entry].id,"nodes": nodes,"edges": edges})
    }

    pub(super) fn paths(&self, entries: &[usize]) -> Result<(Vec<Value>, bool)> {
        let n = self.nodes.len();
        let limit = self.control.options.paths as usize;
        let mut adj = vec![Vec::new(); n];
        for (i, e) in self.edges.iter().enumerate() {
            if (1..=3).contains(&e.kind) {
                adj[e.source as usize].push(i);
            }
        }
        let mut truncated = false;
        let mut paths = Vec::new();
        let mut previous = vec![None; n];
        let mut queue = VecDeque::new();
        let mut candidates = Vec::new();
        for &entry in entries {
            if paths.len() >= limit {
                truncated = true;
                break;
            }
            previous.fill(None);
            candidates.clear();
            queue.push_back((entry, entry, 0, 0));
            while let Some((node, first, depth, crossings)) = queue.pop_front() {
                self.check()?;
                let mut extended = false;
                if depth < self.control.options.depth {
                    for &i in &adj[node] {
                        let next = self.edges[i].target as usize;
                        if next == entry || previous[next].is_some() {
                            continue;
                        }
                        previous[next] = Some(i);
                        let first = if node == entry { next } else { first };
                        let crossing = i32::from(
                            self.nodes[node].component
                                != self.nodes[next].component,
                        );
                        queue.push_back((
                            next,
                            first,
                            depth + 1,
                            crossings + crossing,
                        ));
                        extended = true;
                    }
                } else if !adj[node].is_empty() {
                    truncated = true;
                }
                if !extended && node != entry {
                    candidates.push(PathCandidate {
                        node: node as i32,
                        first_hop: first as i32,
                        depth,
                        crossings,
                    });
                }
            }
            let selected = self.select(&mut candidates, limit - paths.len());
            self.check()?;
            truncated |= selected.len() < candidates.len();
            for node in selected {
                self.check()?;
                let mut chain = Vec::new();
                let mut current = node as usize;
                while let Some(i) = previous[current] {
                    chain.push(i);
                    current = self.edges[i].source as usize;
                }
                paths.push(self.path(entry, chain.into_iter().rev()));
            }
        }
        Ok((paths, truncated))
    }
}
