use super::*;
use std::collections::VecDeque;
const UNREACHED: i32 = 100;
struct Reach {
    order: Vec<usize>,
    distance: Vec<i32>,
    via: Vec<Option<usize>>,
}

impl Graph<'_> {
    fn reach(&self, start: usize, reverse: bool) -> Result<Reach> {
        let n = self.nodes.len();
        let mut adj = vec![Vec::new(); n];
        for (i, e) in self.edges.iter().enumerate() {
            if !(1..=3).contains(&e.kind) {
                continue;
            }
            let (a, b) = e.endpoints();
            if reverse {
                adj[b].push((a, i));
            } else {
                adj[a].push((b, i));
            }
        }
        let mut q = VecDeque::from([start]);
        let mut r = Reach {
            order: Vec::new(),
            distance: vec![UNREACHED; n],
            via: vec![None; n],
        };
        r.distance[start] = 0;
        while let Some(v) = q.pop_front() {
            self.check()?;
            if v != start {
                r.order.push(v);
            }
            if r.distance[v] >= self.control.options.depth {
                continue;
            }
            for &(u, edge) in &adj[v] {
                if r.distance[u] == UNREACHED {
                    r.distance[u] = r.distance[v] + 1;
                    r.via[u] = Some(edge);
                    q.push_back(u);
                }
            }
        }
        Ok(r)
    }

    pub(super) fn behavior(&self, paths: &mut Vec<Value>) -> Result<Value> {
        let o = &self.control.options;
        let mut view = json!({
            "mode": if o.target == 0 { "targets" } else { "corridor" },
            "source_id": o.entry,
            "max_hops": o.depth,
            "reachable_targets": [],
            "nodes": [],
            "edges": [],
            "cycles": [],
            "complete": false,
            "corridor_complete": false,
            "totals": {
                "reachable_nodes": 0,
                "corridor_nodes": 0,
                "corridor_edges": 0
            }
        });
        if o.target != 0 {
            view["target_id"] = json!(o.target);
        }
        let find = |id| self.find(id).filter(|&i| self.nodes[i].component >= 0);
        let entry = find(o.entry);
        let target = find(o.target);
        if self.limited.is_some()
            || entry.is_none()
            || o.target != 0 && target.is_none()
        {
            view["limits_hit"] = json!([if self.limited.is_some() {
                "analysis_budget"
            } else if entry.is_none() {
                "select_source"
            } else {
                "target_not_found"
            }]);
            return Ok(view);
        }
        let start = entry.ok_or(ERROR)?;
        let reach = self.reach(start, false)?;
        let mut targets = Vec::new();
        for &i in &reach.order {
            if targets.len() >= o.targets as usize && Some(i) != target {
                continue;
            }
            let mut value = self.symbol(i);
            value["distance"] = json!(reach.distance[i]);
            targets.push(value);
        }
        let omitted = reach.order.len() - targets.len();
        let mut limits = Vec::new();
        if omitted > 0 {
            limits.push("target_catalog_budget");
        }
        view["reachable_targets"] = Value::Array(targets);
        view["totals"]["reachable_nodes"] = json!(reach.order.len());
        view["totals"]["omitted_targets"] = json!(omitted);
        let mut complete = true;
        if let Some(end) = target.filter(|_| o.target != 0) {
            let back = self.reach(end, true)?;
            let reachable = reach.distance[end] != UNREACHED;
            view["reachable"] = json!(reachable);
            let keep =
                |i: usize| reach.distance[i] + back.distance[i] <= o.depth;
            let nodes: Vec<_> =
                (0..self.nodes.len()).filter(|&i| keep(i)).collect();
            let edges: Vec<_> = self
                .edges
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    let (a, b) = e.endpoints();
                    ((1..=3).contains(&e.kind)
                        && reach.distance[a] + 1 + back.distance[b] <= o.depth)
                        .then_some(i)
                })
                .collect();
            view["totals"]["corridor_nodes"] = json!(nodes.len());
            view["totals"]["corridor_edges"] = json!(edges.len());
            if nodes.len() > o.corridor_nodes as usize
                || edges.len() > o.corridor_edges as usize
            {
                complete = false;
                limits.push("corridor_budget");
            } else {
                self.evidence.scope.set(1);
                view["nodes"] = Value::Array(
                    nodes.into_iter().map(|i| self.symbol(i)).collect(),
                );
                let mut rows = Vec::new();
                for &i in &edges {
                    rows.push(self.edge(i, false));
                    self.check()?;
                }
                view["edges"] = Value::Array(rows);
                let pairs = edges.iter().map(|&i| self.edges[i].endpoints());
                let cycles = self.scc(self.nodes.len(), pairs, keep)?;
                view["cycles"] = Value::Array(
                    cycles
                        .into_iter()
                        .map(|members| {
                            let ids: Vec<_> = members
                                .into_iter()
                                .map(|i| self.nodes[i].id)
                                .collect();
                            json!({"node_ids": ids})
                        })
                        .collect(),
                );
                self.evidence.scope.set(2);
                let mut saved = Vec::new();
                for through in
                    std::iter::once(None).chain(edges.into_iter().map(Some))
                {
                    if paths.len() >= o.paths as usize {
                        break;
                    }
                    if through.is_none() && !reachable {
                        continue;
                    }
                    let mut v =
                        through.map_or(end, |e| self.edges[e].source as usize);
                    let mut chain = Vec::new();
                    while let Some(edge) = reach.via[v] {
                        chain.push(edge);
                        v = self.edges[edge].source as usize;
                    }
                    chain.reverse();
                    if let Some(edge) = through {
                        chain.push(edge);
                        v = self.edges[edge].target as usize;
                        while let Some(edge) = back.via[v] {
                            chain.push(edge);
                            v = self.edges[edge].target as usize;
                        }
                    }
                    if saved.contains(&chain) {
                        continue;
                    }
                    paths.push(self.path(start, chain.iter().copied()));
                    saved.push(chain);
                    self.check()?;
                }
                self.evidence.scope.set(0);
            }
        }
        view["complete"] = json!(complete && omitted == 0);
        view["corridor_complete"] = json!(complete);
        view["limits_hit"] = json!(limits);
        Ok(view)
    }
}
