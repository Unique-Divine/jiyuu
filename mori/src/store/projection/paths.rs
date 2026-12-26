use super::*;

// Build contiguous adjacency lists in loaded edge order. Both the index
// and the entries retain their scratch charge for the traversal's lifetime.
pub(super) struct Adjacency<T> {
    offsets: ScratchVec<usize>,
    entries: ScratchVec<T>,
}
impl<T: Copy + Default> Adjacency<T> {
    pub(super) fn new(
        n: usize,
        pairs: impl Iterator<Item = (usize, T)> + Clone,
    ) -> Result<Self> {
        let mut offsets = filled(n + 1, 0usize)?;
        for (source, _) in pairs.clone() {
            offsets[source + 1] += 1;
        }
        for i in 1..=n {
            let previous = offsets[i - 1];
            offsets[i] += previous;
        }
        let mut entries = filled(offsets[n], T::default())?;
        let mut cursor = reserved(n)?;
        cursor.extend_from_slice(&offsets[..n]);
        for (source, target) in pairs {
            entries[cursor[source]] = target;
            cursor[source] += 1;
        }
        Ok(Self { offsets, entries })
    }
}
impl<T> std::ops::Index<usize> for Adjacency<T> {
    type Output = [T];
    fn index(&self, i: usize) -> &[T] {
        &self.entries[self.offsets[i]..self.offsets[i + 1]]
    }
}

impl Graph<'_> {
    // Iterative Kosaraju, preserving the loaded edge order in both directions.
    pub(super) fn scc(
        &self,
        n: usize,
        pairs: impl Iterator<Item = (usize, usize)> + Clone,
        active: impl Fn(usize) -> bool,
        mut visit: impl FnMut(&[usize], bool),
    ) -> Result<()> {
        let forward = Adjacency::new(n, pairs.clone())?;
        let reverse = Adjacency::new(n, pairs.map(|(a, b)| (b, a)))?;
        let mut seen = filled(n, false)?;
        let mut order = reserved(n)?;
        let mut dfs = reserved(n)?;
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
        let mut members = reserved(n)?;
        let mut stack = reserved(n)?;
        for &root in order.iter().rev() {
            if seen[root] {
                continue;
            }
            stack.push(root);
            seen[root] = true;
            members.clear();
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
            visit(&members, reverse[root].contains(&root));
        }
        Ok(())
    }

    pub(super) fn cycles(
        &self,
        deps: &[Dependency],
    ) -> Result<(Vec<Value>, usize)> {
        let mut cycles = Vec::new();
        let mut omitted = 0;
        self.scc(
            self.components.len(),
            deps.iter().map(|d| (d.source as usize, d.target as usize)),
            |_| true,
            |members, _| {
                self.response.singles(1 + members.len()); // array and every ID
                let ids = members.iter().map(|&i| self.component_id(i as i32));
                if members.len() == 1
                    || members.iter().any(|&i| self.components[i].displayed < 0)
                {
                    omitted += usize::from(members.len() > 1);
                    // The C renderer copied the IDs before testing visibility.
                    ids.for_each(drop);
                } else {
                    self.response.singles(1);
                    self.response.fields(1);
                    cycles
                        .push(json!({"component_ids": ids.collect::<Vec<_>>()}));
                }
            },
        )?;
        Ok((cycles, omitted))
    }

    pub(super) fn path(
        &self,
        entry: usize,
        chain: impl Iterator<Item = usize>,
    ) -> Value {
        self.response.singles(3); // path, nodes and edges
        self.response.fields(1);
        let mut nodes = vec![self.symbol(entry)];
        let mut edges = Vec::new();
        for i in chain {
            nodes.push(self.symbol(self.edges[i].target as usize));
            edges.push(self.edge(i, false));
        }
        self.response.fields(2);
        json!({"entrypoint_id": self.nodes[entry].id,"nodes": nodes,"edges": edges})
    }

    pub(super) fn paths(&self, entries: &[usize]) -> Result<(Vec<Value>, bool)> {
        let n = self.nodes.len();
        let limit = self.control.options.paths as usize;
        let adj = Adjacency::new(
            n,
            self.edges.iter().enumerate().filter_map(|(i, e)| {
                (1..=3).contains(&e.kind).then_some((e.source as usize, i))
            }),
        )?;
        let mut truncated = false;
        let mut paths = Vec::new();
        let mut previous = filled(n, None)?;
        let mut queue = reserved(n)?;
        let mut candidates = reserved(n)?;
        for &entry in entries {
            if paths.len() >= limit {
                truncated = true;
                break;
            }
            previous.fill(None);
            candidates.clear();
            queue.clear();
            queue.push((entry, entry, 0, 0));
            let mut cursor = 0;
            while let Some(&(node, first, depth, crossings)) = queue.get(cursor)
            {
                cursor += 1;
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
                        queue.push((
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
            let selected = self.select(&mut candidates, limit - paths.len())?;
            self.check()?;
            truncated |= selected.len() < candidates.len();
            for &node in selected.iter() {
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
