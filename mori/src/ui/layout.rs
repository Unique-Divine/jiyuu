//! Anchored 3D graph layout for `GET /api/layout`.
//!
//! Nodes start on a ring by directory, at a height given by their call depth.
//! A short ForceAtlas2 run with strong anchor springs then untangles overlaps
//! without moving clusters. The arithmetic order is part of the output: the
//! JSON carries every float in full.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::rc::Rc;

use rusqlite::{Connection, Row, Rows, ffi, params_from_iter, types};
use serde::Serialize;
use serde_json::Value;
use serde_json::ser::{CharEscape, CompactFormatter, Formatter, Serializer};

const DEFAULT_MAX_NODES: c_int = 5000;
const HARD_MAX_NODES: i64 = 10_000_000;

const BARNES_HUT_THETA: f32 = 1.2;
/// Bodies that share a position never separate, so subdivision has a floor.
const OCTREE_MAX_DEPTH: u32 = 26;
const OCTREE_MIN_HALF: f32 = 1e-4;

const REPULSION: f32 = 8.0;
const ANCHOR_SPRING: f32 = 0.25;
const MAX_STEP: f32 = 8.0;
const DEPTH_SPACING: f32 = 50.0;
/// Not `TAU`: the seed positions depend on this rounding.
#[allow(clippy::approx_constant)]
const FULL_TURN: f32 = 6.2832;

/// Ids in one degree query, well under SQLite's bound-parameter limit.
const DEGREE_CHUNK: usize = 500;

unsafe extern "C" {
    fn cbm_store_get_db(store: *mut c_void) -> *mut ffi::sqlite3;
    fn cbm_is_test_file_path(path: *const c_char) -> bool;
    fn cbm_runtime_getenv(name: *const c_char) -> *const c_char;
}

/// The store's connection, borrowed.
///
/// # Safety
///
/// `store` must be null or an open store that outlives the connection.
pub(crate) unsafe fn connection(store: *mut c_void) -> Option<Connection> {
    // SAFETY: the caller supplies the store. from_handle does not own it.
    unsafe {
        let db = cbm_store_get_db(store);
        (!db.is_null())
            .then(|| Connection::from_handle(db).ok())
            .flatten()
    }
}

/// A column as SQLite's C text reader gives it: raw bytes up to a NUL.
pub(crate) fn text(row: &Row<'_>, column: usize) -> Option<CString> {
    match row.get_ref(column).ok()? {
        types::ValueRef::Text(bytes) | types::ValueRef::Blob(bytes) => {
            let end = bytes.iter().position(|&byte| byte == 0);
            CString::new(&bytes[..end.unwrap_or(bytes.len())]).ok()
        }
        _ => None,
    }
}

/// A line number column. NULL reads as 0.
fn line(row: &Row<'_>, column: usize) -> c_int {
    row.get::<_, i64>(column).unwrap_or(0) as c_int
}

// ── Graph rows ───────────────────────────────────────────────────

pub(crate) const NODE_COLUMNS: &str = "id, label, name, qualified_name, file_path, start_line, end_line, properties";

/// One node row, in `NODE_COLUMNS` order.
pub(crate) struct NodeRow {
    id: i64,
    label: Option<CString>,
    name: Option<CString>,
    qualified_name: Option<CString>,
    file_path: Option<CString>,
    start_line: c_int,
    end_line: c_int,
    properties: Option<CString>,
}

impl NodeRow {
    pub(crate) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            label: text(row, 1),
            name: text(row, 2),
            qualified_name: text(row, 3),
            file_path: text(row, 4),
            start_line: line(row, 5),
            end_line: line(row, 6),
            properties: text(row, 7),
        })
    }

    fn label(&self) -> &[u8] {
        bytes(&self.label)
    }
}

fn bytes(value: &Option<CString>) -> &[u8] {
    value.as_deref().map_or(b"", CStr::to_bytes)
}

#[derive(Default)]
struct Flags {
    entry: bool,
    test: bool,
    exported: bool,
    route: bool,
}

/// Properties hold flags as JSON booleans, SQLite's integer 1 or strings.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64() != Some(0.0),
        Some(Value::String(value)) => !matches!(&**value, "" | "0" | "false"),
        _ => false,
    }
}

fn flags(properties: &[u8]) -> Flags {
    let Ok(Value::Object(properties)) = serde_json::from_slice(properties)
    else {
        return Flags::default();
    };
    Flags {
        entry: truthy(properties.get("is_entry_point")),
        test: truthy(properties.get("is_test")),
        exported: truthy(properties.get("is_exported")),
        route: properties
            .get("route_path")
            .and_then(Value::as_str)
            .is_some_and(|path| !path.is_empty()),
    }
}

// ── Node appearance ──────────────────────────────────────────────

/// Star color by degree, from red dwarfs (leaves) to blue giants (hubs).
fn stellar_color(degree: c_int) -> u32 {
    match degree {
        ..=1 => 0xff6050,
        2..=3 => 0xff8855,
        4..=5 => 0xffa060,
        6..=8 => 0xffc070,
        9..=12 => 0xffe080,
        13..=18 => 0xfff0c0,
        19..=25 => 0xfff8e8,
        26..=35 => 0xe8e8ff,
        36..=50 => 0xc0d0ff,
        _ => 0x80a0ff,
    }
}

fn node_size(label: &[u8], degree: c_int) -> f32 {
    let base = match label {
        b"Project" => 20.0,
        b"Package" | b"Module" => 15.0,
        b"Folder" => 12.0,
        b"File" => 8.0,
        b"Class" | b"Struct" | b"Interface" => 6.0,
        _ => 4.0,
    };
    let boost = if degree > 5 {
        (degree as f32 * 0.3).min(10.0)
    } else {
        0.0
    };
    base + boost
}

fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2_166_136_261, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
    })
}

/// The next value in [-0.5, 0.5) of a repeatable jitter stream.
fn jitter(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
    ((*seed >> 16) & 0x7FFF) as f32 / 32768.0 - 0.5
}

/// The first three directory components, up to 255 bytes.
fn cluster_key(path: &[u8]) -> &[u8] {
    let end = path
        .iter()
        .enumerate()
        .filter(|&(_, &byte)| byte == b'/')
        .nth(2)
        .map_or(path.len(), |(index, _)| index);
    &path[..end.min(255)]
}

/// Requested node budget, or the default, under the configured ceiling.
fn clamp_max_nodes(requested: c_int) -> c_int {
    // SAFETY: the name is a C literal. The value is read before another call.
    let ceiling = unsafe {
        let value = cbm_runtime_getenv(c"CBM_UI_MAX_RENDER_NODES".as_ptr());
        (!value.is_null()).then(|| CStr::from_ptr(value))
    }
    .and_then(|value| value.to_str().ok())
    .and_then(|value| value.trim_ascii_start().parse::<i64>().ok())
    .filter(|&value| value > 0)
    .map_or(HARD_MAX_NODES, |value| value.min(HARD_MAX_NODES));
    let requested = if requested <= 0 {
        DEFAULT_MAX_NODES
    } else {
        requested
    };
    requested.min(ceiling as c_int)
}

// ── Barnes-Hut octree ────────────────────────────────────────────

type Vec3 = [f32; 3];

/// Child 0 is the root, which is never a child, so 0 marks an empty slot.
struct Cell {
    center: Vec3,
    half: f32,
    centroid: Vec3,
    mass: f32,
    body: Option<usize>,
    children: [u32; 8],
}

struct Octree(Vec<Cell>);

impl Octree {
    fn new(center: Vec3, half: f32) -> Self {
        Self(vec![Cell::new(center, half)])
    }

    /// The child of `cell` that holds `at`, created on first use.
    fn child(&mut self, cell: usize, at: Vec3) -> usize {
        let Cell { center, half, .. } = self.0[cell];
        let octant = (0..3)
            .filter(|&axis| at[axis] >= center[axis])
            .fold(0, |octant, axis| octant | 1 << axis);
        let existing = self.0[cell].children[octant];
        if existing != 0 {
            return existing as usize;
        }
        let half = half * 0.5;
        let index = self.0.len();
        self.0.push(Cell::new(
            std::array::from_fn(|axis| {
                center[axis] + if octant & 1 << axis != 0 { half } else { -half }
            }),
            half,
        ));
        self.0[cell].children[octant] = index as u32;
        index
    }

    fn insert(&mut self, body: usize, at: Vec3, mass: f32) {
        self.insert_at(0, body, at, mass, 0);
    }

    fn insert_at(
        &mut self,
        index: usize,
        body: usize,
        at: Vec3,
        mass: f32,
        depth: u32,
    ) {
        let cell = &mut self.0[index];
        if cell.mass == 0.0 && cell.body.is_none() {
            cell.body = Some(body);
            cell.centroid = at;
            cell.mass = mass;
            return;
        }
        // At the floor, fold the body into this cell as an aggregate.
        if depth >= OCTREE_MAX_DEPTH || cell.half < OCTREE_MIN_HALF {
            cell.absorb(at, mass);
            cell.body = None;
            return;
        }
        if let Some(resident) = cell.body.take() {
            let (at, mass) = (cell.centroid, cell.mass);
            let child = self.child(index, at);
            self.insert_at(child, resident, at, mass, depth + 1);
        }
        self.0[index].absorb(at, mass);
        let child = self.child(index, at);
        self.insert_at(child, body, at, mass, depth + 1);
    }

    fn repulse(
        &self,
        index: usize,
        body: usize,
        at: Vec3,
        mass: f32,
        force: &mut Vec3,
    ) {
        let cell = &self.0[index];
        if cell.mass == 0.0 || cell.body == Some(body) {
            return;
        }
        let delta: Vec3 =
            std::array::from_fn(|axis| at[axis] - cell.centroid[axis]);
        let mut distance = length(delta);
        if cell.body.is_some()
            || cell.half * 2.0 / (distance + 0.001) < BARNES_HUT_THETA
        {
            if distance < 0.01 {
                distance = 0.01;
            }
            let push = REPULSION * mass * cell.mass / distance;
            for axis in 0..3 {
                force[axis] += push * delta[axis] / distance;
            }
            return;
        }
        for &child in cell.children.iter().filter(|&&child| child != 0) {
            self.repulse(child as usize, body, at, mass, force);
        }
    }
}

impl Cell {
    fn new(center: Vec3, half: f32) -> Self {
        Self {
            center,
            half,
            centroid: [0.0; 3],
            mass: 0.0,
            body: None,
            children: [0; 8],
        }
    }

    fn absorb(&mut self, at: Vec3, mass: f32) {
        let total = self.mass + mass;
        for (centroid, at) in self.centroid.iter_mut().zip(at) {
            *centroid = (*centroid * self.mass + at * mass) / total;
        }
        self.mass = total;
    }
}

fn length([x, y, z]: Vec3) -> f32 {
    (x * x + y * y + z * z).sqrt()
}

pub(crate) struct Body {
    pub(crate) at: Vec3,
    anchor: Vec3,
    mass: f32,
}

impl Body {
    pub(crate) fn new(at: Vec3, mass: f32) -> Self {
        Self {
            at,
            anchor: at,
            mass,
        }
    }
}

/// Refine positions in place: repulsion, edge attraction and anchor springs.
/// `edges` hold indices into `bodies`.
pub(crate) fn optimize(bodies: &mut [Body], edges: &[(usize, usize)]) {
    // Past 100k bodies the anchors already dominate what is visible.
    let iterations = match bodies.len() {
        500_001.. => 10,
        100_001.. => 20,
        _ => 40,
    };
    for _ in 0..iterations {
        let mut min = [1e9_f32; 3];
        let mut max = [-1e9_f32; 3];
        for body in &*bodies {
            for axis in 0..3 {
                min[axis] = min[axis].min(body.at[axis]);
                max[axis] = max[axis].max(body.at[axis]);
            }
        }
        let extent = (max[0] - min[0]).max(max[1] - min[1]).max(max[2] - min[2]);
        let mut tree = Octree::new(
            std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5),
            extent * 0.5 + 1.0,
        );
        for (index, body) in bodies.iter().enumerate() {
            tree.insert(index, body.at, body.mass);
        }
        let mut forces = vec![[0.0_f32; 3]; bodies.len()];
        for (index, (body, force)) in bodies.iter().zip(&mut forces).enumerate()
        {
            tree.repulse(0, index, body.at, body.mass, force);
        }
        for &(source, target) in edges {
            for axis in 0..3 {
                let pull = bodies[target].at[axis] - bodies[source].at[axis];
                forces[source][axis] += pull;
                forces[target][axis] -= pull;
            }
        }
        for (body, mut force) in bodies.iter_mut().zip(forces) {
            for (axis, force) in force.iter_mut().enumerate() {
                *force += (body.anchor[axis] - body.at[axis])
                    * ANCHOR_SPRING
                    * body.mass;
            }
            let strength = length(force);
            let speed = if strength > MAX_STEP {
                MAX_STEP / (strength + 0.001)
            } else {
                1.0
            };
            for (at, force) in body.at.iter_mut().zip(force) {
                *at += force * speed;
            }
        }
    }
}

/// Hops from the nearest entry point: a file, module, package or route, or a
/// node without incoming edges when there is none of those. Unreached is 0.
fn call_depths(nodes: &[NodeRow], edges: &[(usize, usize)]) -> Vec<c_int> {
    let mut outgoing = vec![Vec::new(); nodes.len()];
    let mut has_caller = vec![false; nodes.len()];
    for &(source, target) in edges {
        outgoing[source].push(target);
        has_caller[target] = true;
    }
    let mut queue: VecDeque<usize> = (0..nodes.len())
        .filter(|&node| {
            matches!(
                nodes[node].label(),
                b"Route" | b"File" | b"Module" | b"Package"
            )
        })
        .collect();
    if queue.is_empty() {
        queue.extend((0..nodes.len()).filter(|&node| !has_caller[node]));
    }
    let mut depths = vec![None; nodes.len()];
    for &node in &queue {
        depths[node] = Some(0);
    }
    while let Some(node) = queue.pop_front() {
        let next = depths[node].map(|depth| depth + 1);
        for &target in &outgoing[node] {
            if depths[target].is_none() {
                depths[target] = next;
                queue.push_back(target);
            }
        }
    }
    depths.into_iter().map(Option::unwrap_or_default).collect()
}

// ── Layout ───────────────────────────────────────────────────────

pub(crate) struct Node {
    pub(crate) id: i64,
    pub(crate) at: Vec3,
    pub(crate) label: Option<CString>,
    pub(crate) name: Option<CString>,
    pub(crate) qualified_name: Option<CString>,
    pub(crate) file_path: Option<CString>,
    pub(crate) start_line: c_int,
    pub(crate) end_line: c_int,
    pub(crate) size: f32,
    pub(crate) color: u32,
    pub(crate) in_calls: c_int,
    pub(crate) out_calls: c_int,
    pub(crate) status: Option<Cow<'static, CStr>>,
}

pub(crate) struct Edge {
    pub(crate) source: i64,
    pub(crate) target: i64,
    pub(crate) kind: Option<Rc<CStr>>,
}

#[derive(Default)]
pub(crate) struct Layout {
    pub(crate) nodes: Vec<Node>,
    pub(crate) edges: Vec<Edge>,
    /// Nodes in the project or region, which can exceed `nodes`.
    pub(crate) total_nodes: c_int,
}

struct EdgeSet {
    /// Indices into the node slice.
    ends: Vec<(usize, usize)>,
    kinds: Vec<Rc<CStr>>,
    /// Nodes that handle a Route.
    handlers: Vec<bool>,
    /// Every read succeeded, so a node without evidence can be called dead.
    complete: bool,
}

/// Edge types by count, most first. Ties keep the order of this statement.
const EDGE_TYPES: &str = "
    WITH RECURSIVE v(x) AS (SELECT MIN(type) FROM edges WHERE project = ?1 UNION ALL
      SELECT (SELECT MIN(type) FROM edges WHERE project = ?1 AND type > v.x) FROM v
      WHERE v.x IS NOT NULL)
    SELECT x, (SELECT COUNT(*) FROM edges WHERE project = ?1 AND type = v.x) AS c
    FROM v WHERE x IS NOT NULL ORDER BY c DESC";

/// The selected columns decide which index SQLite scans, and so the row order.
const EDGES_OF_TYPE: &str =
    "SELECT id, project, source_id, target_id, type, properties
     FROM edges WHERE project = ?1 AND type = ?2";

impl EdgeSet {
    fn read(db: &Connection, project: &CStr, nodes: &[NodeRow]) -> Self {
        let mut set = Self {
            ends: Vec::new(),
            kinds: Vec::new(),
            handlers: vec![false; nodes.len()],
            complete: true,
        };
        let index: HashMap<i64, usize> = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.id, index))
            .collect();
        let kinds = db.prepare(EDGE_TYPES).and_then(|mut statement| {
            statement
                .query_map([Raw(project)], |row| Ok(text(row, 0)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        });
        let Ok(kinds) = kinds else {
            set.complete = false;
            return set;
        };
        for kind in kinds.into_iter().flatten() {
            let rows = db.prepare(EDGES_OF_TYPE).and_then(|mut found| {
                found
                    .query_map([Raw(project), Raw(&kind)], |row| {
                        Ok((row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<Vec<(i64, i64)>>>()
            });
            let Ok(rows) = rows else {
                set.complete = false;
                continue;
            };
            let kind: Rc<CStr> = kind.into();
            for (source, target) in rows {
                let source = index.get(&source).copied();
                if let Some(source) = source
                    && &*kind == c"HANDLES"
                {
                    match is_route(db, target) {
                        Ok(true) => set.handlers[source] = true,
                        Ok(false) => {}
                        Err(_) => set.complete = false,
                    }
                }
                if let (Some(source), Some(&target)) =
                    (source, index.get(&target))
                {
                    set.ends.push((source, target));
                    set.kinds.push(Rc::clone(&kind));
                }
            }
        }
        set
    }
}

/// Binds a C string as text, whatever its encoding.
#[derive(Clone, Copy)]
pub(crate) struct Raw<'a>(pub(crate) &'a CStr);

impl rusqlite::ToSql for Raw<'_> {
    fn to_sql(&self) -> rusqlite::Result<types::ToSqlOutput<'_>> {
        let bytes = types::ValueRef::Text(self.0.to_bytes());
        Ok(types::ToSqlOutput::Borrowed(bytes))
    }
}

/// A missing node is an error, like a failed read.
fn is_route(db: &Connection, id: i64) -> rusqlite::Result<bool> {
    db.prepare("SELECT label FROM nodes WHERE id = ?1")?
        .query_row([id], |row| Ok(text(row, 0).as_deref() == Some(c"Route")))
}

/// Edges of `kind` at each node's `end` column, over the whole graph.
fn degrees(
    db: &Connection,
    nodes: &[NodeRow],
    end: &str,
    kind: &str,
) -> rusqlite::Result<Vec<c_int>> {
    let mut counts = HashMap::new();
    for chunk in nodes.chunks(DEGREE_CHUNK) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut statement = db.prepare(&format!(
            "SELECT {end}, COUNT(*) FROM edges
             WHERE {end} IN ({marks}) AND type = '{kind}' GROUP BY {end}"
        ))?;
        let mut rows = statement
            .query(params_from_iter(chunk.iter().map(|node| node.id)))?;
        while let Some(row) = rows.next()? {
            counts.insert(row.get::<_, i64>(0)?, row.get(1)?);
        }
    }
    Ok(nodes
        .iter()
        .map(|node| counts.get(&node.id).copied().unwrap_or(0))
        .collect())
}

/// Full-graph degrees. The edges between laid out nodes would not do: a caller
/// outside the node budget still keeps a function alive.
struct Usage {
    in_calls: Vec<c_int>,
    out_calls: Vec<c_int>,
    in_usage: Vec<c_int>,
    in_references: Vec<c_int>,
}

impl Usage {
    fn read(db: &Connection, nodes: &[NodeRow]) -> rusqlite::Result<Self> {
        Ok(Self {
            in_calls: degrees(db, nodes, "target_id", "CALLS")?,
            out_calls: degrees(db, nodes, "source_id", "CALLS")?,
            in_usage: degrees(db, nodes, "target_id", "USAGE")?,
            in_references: degrees(db, nodes, "target_id", "CALL_REFERENCE")?,
        })
    }
}

/// Collect rows up to the first failed step, as the C readers did.
pub(crate) fn read_rows<T>(
    mut rows: Rows<'_>,
    mut read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Vec<T> {
    let mut found = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let Ok(value) = read(row) else { break };
        found.push(value);
    }
    found
}

/// Lay out up to `max_nodes` nodes of `project`; 0 or less is the default.
/// A failed search gives an empty layout.
pub(crate) fn compute(
    db: &Connection,
    project: &CStr,
    max_nodes: c_int,
) -> Layout {
    let search = || -> rusqlite::Result<(c_int, Vec<NodeRow>)> {
        let project = Raw(project);
        let total = db.query_row(
            "SELECT COUNT(*) FROM nodes WHERE project = ?1",
            [project],
            |row| row.get(0),
        )?;
        let mut statement = db.prepare(&format!(
            "SELECT {NODE_COLUMNS} FROM nodes WHERE project = ?1
             ORDER BY name, project, file_path, qualified_name LIMIT {}",
            clamp_max_nodes(max_nodes)
        ))?;
        let nodes = statement
            .query_map([project], NodeRow::read)?
            .collect::<rusqlite::Result<_>>()?;
        Ok((total, nodes))
    };
    search().map_or_else(
        |_| Layout::default(),
        |(total, nodes)| from_nodes(db, project, nodes, total),
    )
}

/// Seed, refine and classify `rows`.
pub(crate) fn from_nodes(
    db: &Connection,
    project: &CStr,
    rows: Vec<NodeRow>,
    total_nodes: c_int,
) -> Layout {
    if rows.is_empty() {
        return Layout {
            total_nodes,
            ..Layout::default()
        };
    }
    let edges = EdgeSet::read(db, project, &rows);
    let mut degree = vec![0; rows.len()];
    for &(source, target) in &edges.ends {
        degree[source] += 1;
        degree[target] += 1;
    }
    let depths = call_depths(&rows, &edges.ends);
    let mut bodies: Vec<Body> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            seed_body(row, depths[index], (degree[index] + 1) as f32)
        })
        .collect();
    optimize(&mut bodies, &edges.ends);

    let layout_edges = edges
        .ends
        .iter()
        .zip(&edges.kinds)
        .map(|(&(source, target), kind)| Edge {
            source: rows[source].id,
            target: rows[target].id,
            kind: Some(Rc::clone(kind)),
        })
        .collect();
    let usage = Usage::read(db, &rows).ok();
    let nodes = rows
        .into_iter()
        .zip(&bodies)
        .enumerate()
        .map(|(index, (row, body))| {
            // After a failed read every callable counts as used once.
            let (in_calls, out_calls, uses) =
                usage.as_ref().map_or((1, 0, 1), |usage| {
                    (
                        usage.in_calls[index],
                        usage.out_calls[index],
                        usage.in_usage[index] + usage.in_references[index],
                    )
                });
            let status = status(
                &row,
                edges.complete.then_some(edges.handlers[index]),
                in_calls,
                uses,
            );
            Node {
                id: row.id,
                at: body.at,
                size: node_size(row.label(), degree[index]),
                color: stellar_color(degree[index]),
                label: row.label,
                name: row.name,
                qualified_name: row.qualified_name,
                file_path: row.file_path,
                start_line: row.start_line,
                end_line: row.end_line,
                in_calls,
                out_calls,
                status: Some(Cow::Borrowed(status)),
            }
        })
        .collect();
    Layout {
        nodes,
        edges: layout_edges,
        total_nodes,
    }
}

/// Place a node on the ring by its directory, with jitter from its name.
fn seed_body(row: &NodeRow, depth: c_int, mass: f32) -> Body {
    let hash = fnv1a(cluster_key(bytes(&row.file_path)));
    let angle = (hash & 0xFFFF) as f32 / 65535.0 * FULL_TURN;
    let radius = 500.0 + ((hash >> 16) & 0xFF) as f32 / 255.0 * 250.0;
    let mut seed = fnv1a(bytes(&row.qualified_name));
    let x = radius * libm::cosf(angle) + jitter(&mut seed) * 40.0;
    let y = radius * libm::sinf(angle) + jitter(&mut seed) * 40.0;
    Body::new([x, y, -(depth as f32) * DEPTH_SPACING], mass)
}

/// Dead-code class. `handles_route` is `None` when edges could not be read,
/// and then nothing is called dead.
fn status(
    row: &NodeRow,
    handles_route: Option<bool>,
    in_calls: c_int,
    uses: c_int,
) -> &'static CStr {
    if !matches!(row.label(), b"Function" | b"Method") {
        return c"structural";
    }
    let flags = flags(bytes(&row.properties));
    let in_test_file = row.file_path.as_ref().is_some_and(|path| {
        // SAFETY: the shared predicate reads a NUL-terminated path.
        unsafe { cbm_is_test_file_path(path.as_ptr()) }
    });
    if flags.test || in_test_file {
        c"test"
    } else if flags.entry || flags.route || handles_route == Some(true) {
        c"entry"
    } else if flags.exported {
        c"exported"
    } else if handles_route.is_some() && in_calls == 0 && uses == 0 {
        c"dead"
    } else if in_calls == 1 {
        c"single"
    } else {
        c"normal"
    }
}

// ── JSON ─────────────────────────────────────────────────────────

/// Writes numbers and escapes as yyjson does: exponents start below 1e-6 and
/// at 1e21, and control characters use capital hex. Both writers break ties
/// in the last digit to even. `Display` for `f64` does not.
struct LayoutFormat {
    ascii: bool,
}

impl Formatter for LayoutFormat {
    fn write_f64<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        value: f64,
    ) -> io::Result<()> {
        let mut text = Vec::new();
        CompactFormatter.write_f64(&mut text, value)?;
        text.retain(|&byte| byte != b'+');
        // Below 1e-5 and from 1e16 serde_json already uses an exponent.
        let split = text.iter().position(|&byte| byte == b'e');
        if let Some(split) = split
            && (1e-6..1e21).contains(&value.abs())
        {
            let sign = if value < 0.0 { "-" } else { "" };
            let digits: String = text[..split]
                .iter()
                .filter(|byte| byte.is_ascii_digit())
                .map(|&byte| char::from(byte))
                .collect();
            return if value.abs() < 1.0 {
                write!(writer, "{sign}0.00000{digits}")
            } else {
                let width = value.abs().log10() as usize + 1;
                write!(writer, "{sign}{digits:0<width$}.0")
            };
        }
        writer.write_all(&text)
    }

    fn write_char_escape<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        escape: CharEscape,
    ) -> io::Result<()> {
        match escape {
            CharEscape::AsciiControl(byte) => write!(writer, "\\u{byte:04X}"),
            CharEscape::Quote => writer.write_all(b"\\\""),
            CharEscape::ReverseSolidus => writer.write_all(b"\\\\"),
            CharEscape::Solidus => writer.write_all(b"\\/"),
            CharEscape::Backspace => writer.write_all(b"\\b"),
            CharEscape::FormFeed => writer.write_all(b"\\f"),
            CharEscape::LineFeed => writer.write_all(b"\\n"),
            CharEscape::CarriageReturn => writer.write_all(b"\\r"),
            CharEscape::Tab => writer.write_all(b"\\t"),
        }
    }

    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        if !self.ascii || fragment.is_ascii() {
            return writer.write_all(fragment.as_bytes());
        }
        for character in fragment.chars() {
            if character.is_ascii() {
                write!(writer, "{character}")?;
            } else {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    write!(writer, "\\u{unit:04X}")?;
                }
            }
        }
        Ok(())
    }
}

/// `ascii` also escapes all non-ASCII text.
pub(crate) fn to_json(value: &impl Serialize, ascii: bool) -> Vec<u8> {
    let mut json = Vec::new();
    value
        .serialize(&mut Serializer::with_formatter(
            &mut json,
            LayoutFormat { ascii },
        ))
        .expect("layout JSON has string keys and an in-memory writer");
    json
}

/// Text from source files can be in any encoding. Each byte that is not UTF-8
/// becomes one U+FFFD.
fn readable(value: &CStr) -> Cow<'_, str> {
    value.to_str().map_or_else(
        |_| {
            let mut text = String::new();
            for chunk in value.to_bytes().utf8_chunks() {
                text.push_str(chunk.valid());
                text.extend(chunk.invalid().iter().map(|_| '\u{FFFD}'));
            }
            Cow::Owned(text)
        },
        Cow::Borrowed,
    )
}

#[derive(Serialize)]
pub(crate) struct NodeJson<'a> {
    id: i64,
    x: f64,
    y: f64,
    z: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_path: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    qualified_name: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<c_int>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_line: Option<c_int>,
    size: f64,
    color: String,
    in_calls: c_int,
    out_calls: c_int,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Cow<'a, str>>,
}

#[derive(Serialize)]
pub(crate) struct EdgeJson<'a> {
    source: i64,
    target: i64,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<Cow<'a, str>>,
}

fn finite(value: f32, fallback: f64) -> f64 {
    if value.is_finite() {
        f64::from(value)
    } else {
        fallback
    }
}

impl Layout {
    pub(crate) fn nodes_json(&self) -> Vec<NodeJson<'_>> {
        self.nodes
            .iter()
            .map(|node| NodeJson {
                id: node.id,
                x: finite(node.at[0], 0.0),
                y: finite(node.at[1], 0.0),
                z: finite(node.at[2], 0.0),
                label: node.label.as_deref().map(readable),
                name: node.name.as_deref().map(readable),
                file_path: node.file_path.as_deref().map(readable),
                qualified_name: node.qualified_name.as_deref().map(readable),
                start_line: (node.start_line > 0).then_some(node.start_line),
                end_line: (node.end_line > 0).then_some(node.end_line),
                size: finite(node.size, 1.0),
                color: format!("#{:06x}", node.color),
                in_calls: node.in_calls,
                out_calls: node.out_calls,
                status: node.status.as_deref().map(readable),
            })
            .collect()
    }

    pub(crate) fn edges_json(&self) -> Vec<EdgeJson<'_>> {
        self.edges
            .iter()
            .map(|edge| EdgeJson {
                source: edge.source,
                target: edge.target,
                kind: edge.kind.as_deref().map(readable),
            })
            .collect()
    }

    /// The document on its own, in ASCII.
    pub(crate) fn json(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Document<'a> {
            nodes: Vec<NodeJson<'a>>,
            edges: Vec<EdgeJson<'a>>,
            total_nodes: c_int,
        }
        to_json(
            &Document {
                nodes: self.nodes_json(),
                edges: self.edges_json(),
                total_nodes: self.total_nodes,
            },
            true,
        )
    }

    /// Distance from the origin to the farthest node.
    pub(crate) fn radius(&self) -> f64 {
        self.nodes
            .iter()
            .map(|node| node.at.map(f64::from))
            .filter(|at| at.iter().all(|value| value.is_finite()))
            .map(|[x, y, z]| x * x + y * y + z * z)
            .fold(0.0, f64::max)
            .sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_escapes_match_the_former_writer() {
        for (value, expected) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (-50.0, "-50.0"),
            (-751.603_332_519_531_2, "-751.6033325195312"),
            (0.1_f32.into(), "0.10000000149011612"),
            (1e-6, "0.000001"),
            (9.5e-7, "9.5e-7"),
            (2e-7, "2e-7"),
            (1e16, "10000000000000000.0"),
            (1.5e20, "150000000000000000000.0"),
            (1e21, "1e21"),
            (-1.25e22, "-1.25e22"),
        ] {
            assert_eq!(to_json(&value, true), expected.as_bytes(), "{value:e}");
        }
        let text = "a\u{1f}\u{7f}\t/\"é😀";
        assert_eq!(
            to_json(&text, true),
            "\"a\\u001F\u{7f}\\t/\\\"\\u00E9\\uD83D\\uDE00\"".as_bytes()
        );
        assert_eq!(
            to_json(&text, false),
            "\"a\\u001F\u{7f}\\t/\\\"é😀\"".as_bytes()
        );
    }

    #[test]
    fn invalid_utf8_becomes_one_replacement_per_byte() {
        assert_eq!(readable(c"H\xE4\xB8"), "H\u{FFFD}\u{FFFD}");
        assert_eq!(readable(c"caf\xC3\xA9"), "café");
    }

    #[test]
    fn cluster_key_is_three_directories() {
        assert_eq!(cluster_key(b"a/b/c/d.c"), b"a/b/c");
        assert_eq!(cluster_key(b"a/b.c"), b"a/b.c");
        assert_eq!(cluster_key(&[b'x'; 300]).len(), 255);
    }

    #[test]
    fn flags_read_every_stored_representation() {
        let flags = flags(
            br#"{"is_test":1,"is_exported":"0","is_entry_point":"yes","route_path":""}"#,
        );
        assert!(flags.test && flags.entry);
        assert!(!flags.exported && !flags.route);
    }
}

// Namespace cache trial: second run marker.
