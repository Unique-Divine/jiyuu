//! Flows: named entry→terminal call journeys, plus the A→B trace and the
//! reverse-reachability impact view, all over one cached callable graph.
//!
//! A flow starts at a scored entry, follows CALLS with bounded depth and
//! branching, and stops at sinks. Ties break by id, truncation is counted,
//! and the graph is cached per (project, indexed_at).
//!
//! Entry scoring, from stored data only:
//!   +4  is_entry_point / url_path (route handler) property
//!   +2  no callers but real callees (a root of the call DAG)
//!   +1  entry-ish name (main, run*, handle*, serve*, cmd*, on[A-Z]…, *_main)
//!   +1  callees outnumber callers

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, MutexGuard};

use rusqlite::params;

use super::api::clip;
use super::json::{J, Obj};
use super::{Store, Text, c_str, each_row, int, is_test_file, text, with_store};

const MAX_CANDIDATES: usize = 200;
const MAX_FLOWS: usize = 60;
const MAX_DEPTH: u8 = 6;
const MAX_CHILDREN: usize = 4;
const MAX_STEPS: usize = 40;
const MIN_STEPS: usize = 3;
const NODE_CAP: i64 = 500_000;
const TRACE_MAX_DEPTH: u8 = 12;

struct Node {
    id: i64,
    name: Option<Vec<u8>>,
    file_path: Option<Vec<u8>>,
    first_out: usize,
    out_count: usize,
    in_count: usize,
    flagged_entry: bool,
}

struct Flow {
    steps: Vec<usize>,
    parent: Vec<i32>,
    depth: Vec<u8>,
    entry: usize,
    terminal: usize,
    sink_terminated: bool,
    cross_region: bool,
    steps_capped: i32,
}

/// The callable graph in compressed adjacency form, with its flows.
#[derive(Default)]
struct Cache {
    /// `project|indexed_at`; empty when nothing is cached.
    key: Vec<u8>,
    nodes: Vec<Node>,
    out_edges: Vec<usize>,
    /// Callers grouped by callee: impact walks edges backwards.
    in_first: Vec<usize>,
    in_edges: Vec<usize>,
    data_first: Vec<usize>,
    data_count: Vec<usize>,
    data_edges: Vec<usize>,
    flows: Vec<Flow>,
    candidates_dropped: i64,
    callable_total: i64,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    key: Vec::new(),
    nodes: Vec::new(),
    out_edges: Vec::new(),
    in_first: Vec::new(),
    in_edges: Vec::new(),
    data_first: Vec::new(),
    data_count: Vec::new(),
    data_edges: Vec::new(),
    flows: Vec::new(),
    candidates_dropped: 0,
    callable_total: 0,
});

fn lock() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|poisoned| {
        // A panic mid-build may leave a partial graph: start over.
        let mut cache = poisoned.into_inner();
        *cache = Cache::default();
        // Without this every later lock() would see poison and rebuild.
        CACHE.clear_poison();
        cache
    })
}

fn cache_key(store: &Store<'_>) -> Vec<u8> {
    let mut stamp = Vec::new();
    if let Ok(mut statement) = store
        .db
        .prepare("SELECT indexed_at FROM projects WHERE name=?1")
    {
        each_row(&mut statement, [store.project()], |row| {
            stamp = clip(text(row, 0).unwrap_or_default(), 128);
            false
        });
    }
    let mut key = store.project.to_bytes().to_vec();
    key.push(b'|');
    key.extend_from_slice(&stamp);
    clip(key, 1152)
}

// ── Entry scoring ────────────────────────────────────────────────

fn entryish_name(name: Option<&[u8]>) -> bool {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return false;
    };
    if name == b"main" || name == b"run" {
        return true;
    }
    let prefixes: [&[u8]; 6] =
        [b"handle", b"run_", b"serve", b"cmd_", b"do_", b"start"];
    prefixes.iter().any(|prefix| name.starts_with(prefix))
        || (name.starts_with(b"on")
            && name.get(2).is_some_and(u8::is_ascii_uppercase))
        || (name.len() > 5 && name.ends_with(b"_main"))
}

fn score(node: &Node) -> i32 {
    // A test is a journey into the code, not of it, unless flagged an entry.
    if !node.flagged_entry && node.file_path.as_deref().is_some_and(is_test_file)
    {
        return 0;
    }
    i32::from(node.flagged_entry) * 4
        + i32::from(node.in_count == 0 && node.out_count > 0) * 2
        + i32::from(entryish_name(node.name.as_deref()))
        + i32::from(node.out_count > node.in_count)
}

// ── Build ────────────────────────────────────────────────────────

impl Cache {
    fn index_of(&self, id: i64) -> Option<usize> {
        self.nodes.binary_search_by_key(&id, |node| node.id).ok()
    }

    /// Ensure the cache holds this project's current graph.
    fn ensure(&mut self, store: &Store<'_>) -> Option<()> {
        let key = cache_key(store);
        if !self.key.is_empty() && self.key == key {
            return Some(());
        }
        *self = Cache::default();
        self.rebuild(store, key)
    }

    fn edges(&self, store: &Store<'_>, edge_type: &str) -> Vec<(usize, usize)> {
        let mut edges = Vec::new();
        let Ok(mut statement) = store.db.prepare(&format!(
            "SELECT source_id, target_id FROM edges WHERE project=?1 AND type='{edge_type}'"
        )) else {
            return edges;
        };
        each_row(&mut statement, [store.project()], |row| {
            if let (Some(source), Some(target)) =
                (self.index_of(int(row, 0)), self.index_of(int(row, 1)))
                && source != target
            {
                edges.push((source, target));
            }
            true
        });
        edges
    }

    fn rebuild(&mut self, store: &Store<'_>, key: Vec<u8>) -> Option<()> {
        // 1. Callable nodes with entry flags.
        let mut statement = store
            .db
            .prepare(
                "SELECT id, name, file_path, \
                 COALESCE(json_extract(properties,'$.is_entry_point'),0), \
                 CASE WHEN json_extract(properties,'$.url_path') IS NOT NULL THEN 1 ELSE 0 END \
                 FROM nodes WHERE project=?1 AND label IN ('Function','Method') \
                 ORDER BY id LIMIT ?2",
            )
            .ok()?;
        let mut nodes = Vec::new();
        each_row(
            &mut statement,
            params![store.project(), NODE_CAP + 1],
            |row| {
                nodes.push(Node {
                    id: int(row, 0),
                    name: text(row, 1),
                    file_path: text(row, 2),
                    first_out: 0,
                    out_count: 0,
                    in_count: 0,
                    flagged_entry: int(row, 3) as i32 != 0
                        || int(row, 4) as i32 != 0,
                });
                true
            },
        );
        drop(statement);
        let n = nodes.len();
        self.callable_total = n as i64;
        if n == 0 || n as i64 > NODE_CAP {
            // Empty, or past the honest bound: no flows rather than partial ones.
            self.key = key;
            return Some(());
        }
        self.nodes = nodes;

        // 2. CALLS and DATA_FLOWS between these callables, in compressed form.
        let calls = self.edges(store, "CALLS");
        let data = self.edges(store, "DATA_FLOWS");
        self.data_count = vec![0; n];
        for &(source, _) in &data {
            self.data_count[source] += 1;
        }
        self.data_first = prefix_sums(&self.data_count);
        self.data_edges =
            fill(&self.data_first, data.iter().copied(), data.len());

        for &(source, target) in &calls {
            self.nodes[source].out_count += 1;
            self.nodes[target].in_count += 1;
        }
        let out_counts: Vec<usize> =
            self.nodes.iter().map(|node| node.out_count).collect();
        for (node, first) in self.nodes.iter_mut().zip(prefix_sums(&out_counts))
        {
            node.first_out = first;
        }
        let out_first: Vec<usize> =
            self.nodes.iter().map(|node| node.first_out).collect();
        self.out_edges = fill(&out_first, calls.iter().copied(), calls.len());
        let in_counts: Vec<usize> =
            self.nodes.iter().map(|node| node.in_count).collect();
        self.in_first = prefix_sums(&in_counts);
        self.in_edges = fill(
            &self.in_first,
            calls.iter().map(|&(source, target)| (target, source)),
            calls.len(),
        );

        // 3. Score candidates, walk flows, dedup by (entry, terminal).
        let mut candidates: Vec<(usize, i32)> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (index, score(node)))
            .filter(|&(index, score)| {
                score > 0 && self.nodes[index].out_count > 0
            })
            .collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let considered = candidates.len().min(MAX_CANDIDATES);
        self.candidates_dropped = (candidates.len() - considered) as i64;

        let mut flows = Vec::new();
        let mut seen = HashSet::new();
        for &(entry, _) in &candidates[..considered] {
            if flows.len() >= MAX_FLOWS * 2 {
                break;
            }
            let mut flow = self.walk(entry);
            if flow.steps.len() < MIN_STEPS
                || !seen.insert((
                    self.nodes[flow.entry].id,
                    self.nodes[flow.terminal].id,
                ))
            {
                continue;
            }
            // Cross-region when any two steps live in different regions.
            let mut first_region = -1;
            for &step in &flow.steps {
                let Some(file) = &self.nodes[step].file_path else {
                    continue;
                };
                let region = store.region(file);
                if region < 0 {
                    continue;
                }
                if first_region < 0 {
                    first_region = region;
                } else if region != first_region {
                    flow.cross_region = true;
                    break;
                }
            }
            flows.push(flow);
        }
        // Sink-terminated first, then longer, then entry order.
        flows.sort_by(|a, b| {
            b.sink_terminated
                .cmp(&a.sink_terminated)
                .then(b.steps.len().cmp(&a.steps.len()))
                .then(a.entry.cmp(&b.entry))
        });
        flows.truncate(MAX_FLOWS);
        self.flows = flows;
        self.key = key;
        Some(())
    }

    /// Depth-first from `entry`, children capped and ordered by (more
    /// callees, lower index): the busiest callee reads as the trunk.
    fn walk(&self, entry: usize) -> Flow {
        let mut flow = Flow {
            steps: Vec::new(),
            parent: Vec::new(),
            depth: Vec::new(),
            entry,
            terminal: entry,
            sink_terminated: false,
            cross_region: false,
            steps_capped: 0,
        };
        let mut visited = vec![false; self.nodes.len()];
        let mut stack: Vec<(usize, i32, u8)> = vec![(entry, -1, 0)];
        let stack_cap = MAX_STEPS * MAX_CHILDREN;
        let mut deepest: i32 = -1;
        while flow.steps.len() < MAX_STEPS {
            let Some((index, parent, depth)) = stack.pop() else {
                break;
            };
            if visited[index] {
                continue;
            }
            visited[index] = true;
            let step = flow.steps.len() as i32;
            flow.steps.push(index);
            flow.parent.push(parent);
            flow.depth.push(depth);
            let node = &self.nodes[index];
            if i32::from(depth) > deepest
                || (i32::from(depth) == deepest
                    && node.out_count == 0
                    && !flow.sink_terminated)
            {
                deepest = depth.into();
                flow.terminal = index;
                flow.sink_terminated = node.out_count == 0;
            }
            if depth >= MAX_DEPTH {
                continue;
            }
            // Keep the best few unvisited callees, best first.
            let mut picked: Vec<usize> = Vec::with_capacity(MAX_CHILDREN);
            for &callee in
                &self.out_edges[node.first_out..node.first_out + node.out_count]
            {
                if visited[callee] {
                    continue;
                }
                let candidate = &self.nodes[callee];
                let mut at = picked.len();
                while at > 0 {
                    let have = &self.nodes[picked[at - 1]];
                    if have.out_count > candidate.out_count
                        || (have.out_count == candidate.out_count
                            && picked[at - 1] < callee)
                    {
                        break;
                    }
                    at -= 1;
                }
                if picked.len() < MAX_CHILDREN {
                    picked.insert(at, callee);
                } else {
                    if at < MAX_CHILDREN {
                        picked.pop();
                        picked.insert(at, callee);
                    }
                    flow.steps_capped += 1;
                }
            }
            // Push worst first so the best pops next.
            for &callee in picked.iter().rev() {
                if stack.len() < stack_cap {
                    stack.push((callee, step, depth + 1));
                }
            }
        }
        flow
    }

    /// Resolve an endpoint by id, or by qualified name when id < 0, to a
    /// cache index.
    fn resolve(
        &self,
        store: &Store<'_>,
        mut id: i64,
        qualified_name: Option<&[u8]>,
    ) -> Option<usize> {
        if id < 0
            && let Some(qualified_name) = qualified_name.filter(|name| !name.is_empty())
            && let Ok(mut statement) = store.db.prepare(
                "SELECT id FROM nodes WHERE project=?1 AND qualified_name=?2 ORDER BY id LIMIT 1",
            )
        {
            each_row(&mut statement, params![store.project(), Text(qualified_name)], |row| {
                id = int(row, 0);
                false
            });
        }
        if id < 0 {
            return None;
        }
        self.index_of(id)
    }
}

fn prefix_sums(counts: &[usize]) -> Vec<usize> {
    counts
        .iter()
        .scan(0, |offset, &count| {
            let first = *offset;
            *offset += count;
            Some(first)
        })
        .collect()
}

/// Place each `(group, value)` after its group's earlier values.
fn fill(
    first: &[usize],
    pairs: impl Iterator<Item = (usize, usize)>,
    len: usize,
) -> Vec<usize> {
    let mut out = vec![0; len];
    let mut cursor = vec![0; first.len()];
    for (group, value) in pairs {
        out[first[group] + cursor[group]] = value;
        cursor[group] += 1;
    }
    out
}

// ── JSON ─────────────────────────────────────────────────────────

fn node_ref(node: &Node) -> Obj {
    let mut obj = Obj::new();
    obj.put("id", node.id)
        .put(
            "name",
            J::Str(node.name.clone().unwrap_or_else(|| b"?".to_vec())),
        )
        .put_str("file_path", node.file_path.clone());
    obj
}

/// A name with context when the bare name is ambiguous: dunders and short
/// names get their file stem ("datastructures.__init__").
fn display_name(node: &Node) -> Vec<u8> {
    let name = node.name.as_deref().unwrap_or(b"?");
    let ambiguous = name.first() == Some(&b'_') || name.len() <= 3;
    if ambiguous && let Some(path) = &node.file_path {
        let base = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
        let mut stem = clip(base.to_vec(), 128);
        if let Some(dot) = stem.iter().rposition(|&byte| byte == b'.')
            && dot != 0
        {
            stem.truncate(dot);
        }
        stem.push(b'.');
        stem.extend_from_slice(name);
        return clip(stem, 192);
    }
    clip(name.to_vec(), 192)
}

pub(super) fn flows(store: &Store<'_>) -> Option<Vec<u8>> {
    let mut cache = lock();
    cache.ensure(store)?;
    let mut root = Obj::new();
    root.put("callable_total", cache.callable_total)
        .put("candidates_dropped", cache.candidates_dropped);
    let items = cache
        .flows
        .iter()
        .enumerate()
        .map(|(id, flow)| {
            let (entry, terminal) =
                (&cache.nodes[flow.entry], &cache.nodes[flow.terminal]);
            let mut label = display_name(entry);
            label.extend_from_slice(" → ".as_bytes());
            label.extend_from_slice(&display_name(terminal));
            let mut obj = Obj::new();
            obj.put("id", id as i64)
                .put("label", J::Str(clip(label, 512)))
                .put("entry", node_ref(entry))
                .put("terminal", node_ref(terminal))
                .put("steps", flow.steps.len() as i64)
                .put("sink_terminated", flow.sink_terminated)
                .put("cross_region", flow.cross_region);
            if flow.steps_capped > 0 {
                obj.put("steps_capped", flow.steps_capped);
            }
            J::Obj(obj)
        })
        .collect::<Vec<_>>();
    root.put("flows", items);
    J::Obj(root).write()
}

pub(super) fn flow(store: &Store<'_>, flow_id: i32) -> Option<Vec<u8>> {
    let flow_id = usize::try_from(flow_id).ok()?;
    let mut cache = lock();
    cache.ensure(store)?;
    let flow = cache.flows.get(flow_id)?;
    let mut root = Obj::new();
    root.put("id", flow_id as i64)
        .put("entry", node_ref(&cache.nodes[flow.entry]))
        .put("terminal", node_ref(&cache.nodes[flow.terminal]))
        .put("sink_terminated", flow.sink_terminated)
        .put("cross_region", flow.cross_region);
    if flow.steps_capped > 0 {
        root.put("steps_capped", flow.steps_capped);
    }
    // Per-step resolver confidence from the parent's CALLS edge: low values
    // mark steps the resolver was unsure about. Shown, never hidden.
    let mut confidence = store
        .db
        .prepare(
            "SELECT properties FROM edges WHERE project=?1 AND source_id=?2 \
             AND target_id=?3 AND type='CALLS' LIMIT 1",
        )
        .ok();
    let mut steps = Vec::new();
    for (at, &index) in flow.steps.iter().enumerate() {
        let node = &cache.nodes[index];
        let mut obj = Obj::new();
        obj.put("id", node.id)
            .put(
                "name",
                J::Str(node.name.clone().unwrap_or_else(|| b"?".to_vec())),
            )
            .put_str("file_path", node.file_path.clone())
            .put("depth", i32::from(flow.depth[at]))
            .put("parent", flow.parent[at]);
        if let (Some(statement), Ok(parent)) =
            (confidence.as_mut(), usize::try_from(flow.parent[at]))
        {
            let parent_id = cache.nodes[flow.steps[parent]].id;
            each_row(
                statement,
                params![store.project(), parent_id, node.id],
                |row| {
                    if let Some(value) = text(row, 0)
                        .and_then(|properties| J::parse(&properties))
                        .and_then(|properties| {
                            properties
                                .get("confidence")
                                .map(|value| J::num(Some(value)))
                        })
                    {
                        obj.put("confidence", J::Real(value));
                    }
                    false
                },
            );
        }
        steps.push(J::Obj(obj));
    }
    root.put("steps", steps);
    J::Obj(root).write()
}

/// The shortest path between two callables over CALLS or DATA_FLOWS,
/// within a bounded depth.
pub(super) fn trace(
    store: &Store<'_>,
    from: (i64, Option<&[u8]>),
    to: (i64, Option<&[u8]>),
    mode: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let data_mode = mode == Some(b"data");
    let mut cache = lock();
    cache.ensure(store)?;
    if cache.nodes.is_empty() {
        return None;
    }
    let from = cache.resolve(store, from.0, from.1);
    let to = cache.resolve(store, to.0, to.1);
    let mut root = Obj::new();
    root.put("mode", if data_mode { "data" } else { "calls" })
        .put("max_depth", i32::from(TRACE_MAX_DEPTH));
    let (Some(from), Some(to)) = (from, to) else {
        root.put("reachable", false).put(
            "error",
            if from.is_none() {
                "source is not an indexed callable"
            } else {
                "target is not an indexed callable"
            },
        );
        return J::Obj(root).write();
    };

    // Breadth first with parents, bounded depth. -2 marks unvisited.
    let n = cache.nodes.len();
    let mut parent = vec![-2_i64; n];
    let mut depth = vec![0_u8; n];
    let mut queue = vec![from];
    let mut head = 0;
    let mut explored: i64 = 0;
    let mut found = from == to;
    parent[from] = -1;
    while head < queue.len() && !found {
        let node = queue[head];
        head += 1;
        if depth[node] >= TRACE_MAX_DEPTH {
            continue;
        }
        let next = if data_mode {
            let first = cache.data_first[node];
            &cache.data_edges[first..first + cache.data_count[node]]
        } else {
            let node = &cache.nodes[node];
            &cache.out_edges[node.first_out..node.first_out + node.out_count]
        };
        for &next in next {
            if parent[next] != -2 {
                continue;
            }
            parent[next] = node as i64;
            depth[next] = depth[node] + 1;
            explored += 1;
            if next == to {
                found = true;
                break;
            }
            queue.push(next);
        }
    }
    root.put("reachable", found).put("explored", explored);
    if found {
        let mut chain = vec![to];
        let mut node = to;
        while node != from && chain.len() < usize::from(TRACE_MAX_DEPTH) + 2 {
            node = parent[node] as usize;
            chain.push(node);
        }
        let path = chain
            .iter()
            .rev()
            .map(|&index| {
                let node = &cache.nodes[index];
                let mut obj = Obj::new();
                obj.put("id", node.id)
                    .put(
                        "name",
                        J::Str(
                            node.name.clone().unwrap_or_else(|| b"?".to_vec()),
                        ),
                    )
                    .put_str("file_path", node.file_path.clone());
                J::Obj(obj)
            })
            .collect::<Vec<_>>();
        root.put("path", path).put("hops", chain.len() as i64 - 1);
    }
    J::Obj(root).write()
}

// ── Impact: who can reach this symbol? ───────────────────────────
// Every callable that reaches the target over CALLS could notice a change to
// it. Distance-labelled breadth first, honest caps, regions rolled up, and
// test reachers listed apart: those are the tests to run first. Unresolved
// dynamic calls are not edges, so the count is a floor.

const IMPACT_MAX_DEPTH: u8 = 10;
const IMPACT_VISIT_CAP: i64 = 50_000;
const IMPACT_NEAREST_CAP: usize = 30;
const IMPACT_TESTS_CAP: usize = 20;
const IMPACT_REGIONS_CAP: usize = 64;
const IMPACT_REGIONS_SHOWN: usize = 12;

fn reacher(node: &Node, distance: u8) -> J {
    let mut obj = Obj::new();
    obj.put("id", node.id)
        .put(
            "name",
            J::Str(node.name.clone().unwrap_or_else(|| b"?".to_vec())),
        )
        .put_str("file_path", node.file_path.clone())
        .put("distance", i32::from(distance));
    J::Obj(obj)
}

pub(super) fn impact(
    store: &Store<'_>,
    node_id: i64,
    node_qn: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let mut cache = lock();
    cache.ensure(store)?;
    if cache.nodes.is_empty() {
        return None;
    }
    let origin = cache.resolve(store, node_id, node_qn);
    let mut root = Obj::new();
    root.put("basis", "CALLS")
        .put("max_depth", i32::from(IMPACT_MAX_DEPTH))
        .put("visit_cap", IMPACT_VISIT_CAP)
        .put("callable_total", cache.callable_total);
    let Some(origin) = origin else {
        root.put("error", "symbol is not an indexed callable");
        return J::Obj(root).write();
    };
    let nodes = &cache.nodes;
    root.put("node", node_ref(&nodes[origin]));

    let n = nodes.len();
    let mut distance = vec![0_u8; n];
    let mut seen = vec![false; n];
    let mut queue = vec![origin];
    seen[origin] = true;
    let (mut nearest, mut tests_nearest) = (Vec::new(), Vec::new());
    let mut regions: Vec<(Vec<u8>, i32)> = Vec::new();
    let mut file_region: HashMap<Vec<u8>, Option<usize>> = HashMap::new();
    let mut by_distance = [0_i64; IMPACT_MAX_DEPTH as usize];
    let (mut reachable, mut test_count, mut unregioned, mut visited) =
        (0_i64, 0_i64, 0_i64, 0_i64);
    let mut max_distance = 0_u8;
    let (mut truncated, mut depth_capped) = (false, false);
    let mut head = 0;
    while head < queue.len() {
        let node = queue[head];
        head += 1;
        if distance[node] >= IMPACT_MAX_DEPTH {
            depth_capped |= nodes[node].in_count > 0;
            continue;
        }
        let first = cache.in_first[node];
        for &caller in &cache.in_edges[first..first + nodes[node].in_count] {
            if seen[caller] {
                continue;
            }
            if visited >= IMPACT_VISIT_CAP {
                truncated = true;
                break;
            }
            seen[caller] = true;
            distance[caller] = distance[node] + 1;
            let at = distance[caller];
            visited += 1;
            reachable += 1;
            by_distance[usize::from(at) - 1] += 1;
            max_distance = max_distance.max(at);
            let file = nodes[caller].file_path.as_deref();
            if file.is_some_and(is_test_file) {
                test_count += 1;
                if tests_nearest.len() < IMPACT_TESTS_CAP {
                    tests_nearest.push(reacher(&nodes[caller], at));
                }
            } else {
                if nearest.len() < IMPACT_NEAREST_CAP {
                    nearest.push(reacher(&nodes[caller], at));
                }
                // Region rollup, non-test reachers only.
                let region = file.and_then(|file| {
                    *file_region.entry(file.to_vec()).or_insert_with(|| {
                        let (id, name) = store.region_named(file);
                        let name = name.filter(|_| id >= 0)?;
                        regions
                            .iter()
                            .position(|(have, _)| *have == name)
                            .or_else(|| {
                                (regions.len() < IMPACT_REGIONS_CAP).then(|| {
                                    regions.push((name, 0));
                                    regions.len() - 1
                                })
                            })
                    })
                });
                match region {
                    Some(region) => regions[region].1 += 1,
                    None => unregioned += 1,
                }
            }
            queue.push(caller);
        }
        if truncated {
            break;
        }
    }

    root.put("reachable", reachable)
        .put("max_distance", i32::from(max_distance))
        .put("truncated", truncated)
        .put("depth_capped", depth_capped)
        .put(
            "by_distance",
            by_distance[..usize::from(max_distance)]
                .iter()
                .map(|&count| J::Int(count))
                .collect::<Vec<_>>(),
        );
    // Regions, largest first, as the former exchange sort ordered them.
    for a in 0..regions.len() {
        for b in a + 1..regions.len() {
            if regions[b].1 > regions[a].1 {
                regions.swap(a, b);
            }
        }
    }
    let shown = regions.len().min(IMPACT_REGIONS_SHOWN);
    let listed = regions[..shown]
        .iter()
        .map(|(name, count)| {
            let mut obj = Obj::new();
            obj.put("name", J::Str(name.clone())).put("count", *count);
            J::Obj(obj)
        })
        .collect::<Vec<_>>();
    let mut tests = Obj::new();
    tests.put("count", test_count).put("nearest", tests_nearest);
    root.put("regions", listed)
        .put("regions_more", (regions.len() - shown) as i64)
        .put("unregioned", unregioned)
        .put("nearest", nearest)
        .put("tests", tests);
    J::Obj(root).write()
}

// ── C entry points ───────────────────────────────────────────────

#[unsafe(no_mangle)]
extern "C" fn cbm_atlas_flows_cache_clear() {
    *lock() = Cache::default();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_flows_json(
    store: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and a C string.
    unsafe { with_store(store, project, flows) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_flow_json(
    store: *mut c_void,
    project: *const c_char,
    flow_id: c_int,
) -> *mut c_char {
    // SAFETY: C passes a live store and a C string.
    unsafe { with_store(store, project, |store| flow(store, flow_id)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_trace_json(
    store: *mut c_void,
    project: *const c_char,
    from_id: i64,
    from_qn: *const c_char,
    to_id: i64,
    to_qn: *const c_char,
    mode: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and C strings or null.
    let (from_qn, to_qn, mode) =
        unsafe { (c_str(from_qn), c_str(to_qn), c_str(mode)) };
    unsafe {
        with_store(store, project, |store| {
            trace(
                store,
                (from_id, from_qn.map(CStr::to_bytes)),
                (to_id, to_qn.map(CStr::to_bytes)),
                mode.map(CStr::to_bytes),
            )
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_impact_json(
    store: *mut c_void,
    project: *const c_char,
    node_id: i64,
    node_qn: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and C strings or null.
    let node_qn = unsafe { c_str(node_qn) };
    unsafe {
        with_store(store, project, |store| {
            impact(store, node_id, node_qn.map(CStr::to_bytes))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_keeps_data_after_recovering_from_a_panic() {
        let _ = std::thread::spawn(|| {
            let _cache = lock();
            panic!("poison the cache lock");
        })
        .join();
        lock().key = b"project|stamp".to_vec();
        assert_eq!(lock().key, b"project|stamp");
        assert!(!CACHE.is_poisoned());
    }

    #[test]
    fn entry_names_and_display_names() {
        for name in [
            "main", "run", "handle_x", "onClick", "app_main", "serve",
            "start_up",
        ] {
            assert!(entryish_name(Some(name.as_bytes())), "{name}");
        }
        for name in ["", "runner", "on", "onclick", "_main", "mainly"] {
            assert!(!entryish_name(Some(name.as_bytes())), "{name}");
        }
        let node = |name: &str, path: Option<&str>| Node {
            id: 0,
            name: Some(name.into()),
            file_path: path.map(Into::into),
            first_out: 0,
            out_count: 0,
            in_count: 0,
            flagged_entry: false,
        };
        assert_eq!(
            display_name(&node("__init__", Some("a/datastructures.py"))),
            b"datastructures.__init__"
        );
        assert_eq!(display_name(&node("go", Some(".hidden"))), b".hidden.go");
        assert_eq!(display_name(&node("go", None)), b"go");
        assert_eq!(display_name(&node("render", Some("x.py"))), b"render");
    }

    #[test]
    fn adjacency_keeps_edge_order_within_groups() {
        let first = prefix_sums(&[2, 0, 1]);
        assert_eq!(first, [0, 2, 2]);
        assert_eq!(
            fill(&first, [(0, 7), (2, 9), (0, 8)].into_iter(), 3),
            [7, 8, 9]
        );
    }
}
