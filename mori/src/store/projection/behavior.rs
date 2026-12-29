use super::paths::Adjacency;
use super::*;
const UNREACHED: i32 = 100;
struct Reach {
    order: ScratchVec<usize>,
    distance: ScratchVec<i32>,
    via: ScratchVec<Option<usize>>,
}

impl Graph<'_> {
    fn reach(&self, start: usize, reverse: bool) -> Result<Reach> {
        let n = self.nodes.len();
        let adj = Adjacency::new(
            n,
            self.edges.iter().enumerate().filter_map(|(i, e)| {
                let (a, b) = e.endpoints();
                (1..=3).contains(&e.kind).then_some(if reverse {
                    (b, (a, i))
                } else {
                    (a, (b, i))
                })
            }),
        )?;
        let mut q = reserved(n)?;
        q.push(start);
        let mut cursor = 0;
        let mut r = Reach {
            order: reserved(n)?,
            distance: filled(n, UNREACHED)?,
            via: filled(n, None)?,
        };
        r.distance[start] = 0;
        while let Some(&v) = q.get(cursor) {
            cursor += 1;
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
                    q.push(u);
                }
            }
        }
        Ok(r)
    }

    pub(super) fn behavior(&self, paths: &mut Vec<Value>) -> Result<Value> {
        let o = &self.control.options;
        self.response.singles(7); // behavior and its six child containers
        self.response.fields(10 + usize::from(o.target != 0));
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
            self.response.fields(2); // completeness
            self.response.singles(1); // limit
            self.response.fields(3); // totals
            return Ok(view);
        }
        let start = entry.ok_or(ERROR)?;
        let reach = self.reach(start, false)?;
        let mut targets = Vec::new();
        for &i in reach.order.iter() {
            if targets.len() >= o.targets as usize && Some(i) != target {
                continue;
            }
            let mut value = self.symbol(i);
            self.response.fields(1);
            value["distance"] = json!(reach.distance[i]);
            targets.push(value);
        }
        let omitted = reach.order.len() - targets.len();
        let mut limits = Vec::new();
        if omitted > 0 {
            self.response.singles(1);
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
            let nodes = (0..self.nodes.len()).filter(|&i| keep(i));
            let edges = self.edges.iter().enumerate().filter_map(|(i, e)| {
                let (a, b) = e.endpoints();
                ((1..=3).contains(&e.kind)
                    && reach.distance[a] + 1 + back.distance[b] <= o.depth)
                    .then_some(i)
            });
            let node_count = nodes.clone().count();
            let edge_count = edges.clone().count();
            view["totals"]["corridor_nodes"] = json!(node_count);
            view["totals"]["corridor_edges"] = json!(edge_count);
            if node_count > o.corridor_nodes as usize
                || edge_count > o.corridor_edges as usize
            {
                complete = false;
                self.response.singles(1);
                limits.push("corridor_budget");
            } else {
                self.evidence.scope.set(1);
                view["nodes"] =
                    Value::Array(nodes.map(|i| self.symbol(i)).collect());
                let mut rows = Vec::new();
                for i in edges.clone() {
                    rows.push(self.edge(i, false));
                    self.check()?;
                }
                view["edges"] = Value::Array(rows);
                let pairs = edges.clone().map(|i| self.edges[i].endpoints());
                let mut cycles = Vec::new();
                self.scc(
                    self.nodes.len(),
                    pairs,
                    keep,
                    |members, self_edge| {
                        self.response.singles(1 + members.len());
                        if members.len() > 1 || self_edge {
                            self.response.singles(1);
                            self.response.fields(1);
                            let ids: Vec<_> = members
                                .iter()
                                .map(|&i| self.nodes[i].id)
                                .collect();
                            cycles.push(json!({"node_ids": ids}));
                        }
                    },
                )?;
                view["cycles"] = Value::Array(cycles);
                self.evidence.scope.set(2);
                let mut saved = Vec::new();
                for through in std::iter::once(None).chain(edges.map(Some)) {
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
        self.response.fields(6 + usize::from(o.target != 0)); // flags and totals
        view["complete"] = json!(complete && omitted == 0);
        view["corridor_complete"] = json!(complete);
        view["limits_hit"] = json!(limits);
        Ok(view)
    }
}

#[test]
fn dense_graph_scratch_peak_and_release() {
    // The native counters are process-wide. Reset peaks only in this child.
    const CHILD: &str = "MORI_DENSE_PROJECTION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name =
            concat!(module_path!(), "::dense_graph_scratch_peak_and_release");
        let status =
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1])
                .env(CHILD, "1")
                .status()
                .unwrap();
        assert!(status.success());
        return;
    }
    unsafe extern "C" {
        fn cbm_mem_class_live_bytes(class: i32) -> usize;
        fn cbm_mem_class_peak_bytes(class: i32) -> usize;
        fn cbm_mem_class_reset_peaks();
    }
    let db = Connection::open_in_memory().unwrap();
    let control = native::Control {
        options: native::Options {
            depth: 10,
            deadline: u64::MAX,
            ..Default::default()
        },
        started: 0,
        expired: Cell::new(false),
        cancelled: Cell::new(false),
    };
    let mut graph = Graph::new(&db, c"dense", &control);
    const N: usize = 128;
    for i in 0..N {
        graph.nodes.push(Node {
            component: i as i32,
            ..Node::default()
        });
        graph.components.push(Component::default());
        for j in 0..N {
            if i != j {
                graph.edges.push(Edge {
                    id: (i * N + j) as i64,
                    source: i as i32,
                    target: j as i32,
                    kind: 1,
                });
            }
        }
    }
    let adjacency = graph.edges.len() * size_of::<usize>();
    // SAFETY: The isolated process owns the counters. Class zero is OTHER.
    unsafe {
        let base = cbm_mem_class_live_bytes(0);
        let deps = graph.dependencies(false).unwrap();
        let live = base + deps.capacity() * size_of::<Dependency>();
        assert_eq!(cbm_mem_class_live_bytes(0), live);
        cbm_mem_class_reset_peaks();
        assert_eq!(graph.cycles(&deps).unwrap().0.len(), 1);
        assert!(cbm_mem_class_peak_bytes(0) >= live + 2 * adjacency);
        assert_eq!(cbm_mem_class_live_bytes(0), live);
        drop(deps);
        assert_eq!(cbm_mem_class_live_bytes(0), base);
        cbm_mem_class_reset_peaks();
        let reach = graph.reach(0, false).unwrap();
        assert_eq!(reach.order.len(), N - 1);
        assert!(cbm_mem_class_peak_bytes(0) >= base + 2 * adjacency);
        assert!(cbm_mem_class_live_bytes(0) >= base + N * size_of::<i32>());
        drop(reach);
        assert_eq!(cbm_mem_class_live_bytes(0), base);
    }
}
