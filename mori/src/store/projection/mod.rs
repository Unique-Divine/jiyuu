//! Load one SQLite snapshot, group indexed symbols, and render bounded witnesses.
use super::{
    Component, Dependency, ERROR, Edge, Node, PathCandidate, ScratchBytes,
    ScratchVec, TEXT_LIMIT, filled, reserved,
};
use crate::store_param::Param;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::cell::Cell;
use std::ffi::{CStr, CString};
mod behavior;
mod evidence;
mod native;
pub(crate) use native::{Options, cbm_store_architecture_projection};
mod paths;
mod render;
mod wire;

const TYPES: [&str; 22] = [
    "",
    "CALLS",
    "HTTP_CALLS",
    "ASYNC_CALLS",
    "CALL_REFERENCE",
    "IMPORTS",
    "IMPLEMENTS",
    "INHERITS",
    "CONFIGURES",
    "WRITES",
    "READS",
    "USAGE",
    "PUBLISHES",
    "SUBSCRIBES",
    "DEFINES",
    "DEFINES_METHOD",
    "CONTAINS",
    "EMITS",
    "LISTENS_ON",
    "HANDLES",
    "DATA_FLOWS",
    "INFRA_MAPS",
];
const TEXT: usize = 64 * 1024 * 1024;
const JSON: usize = 32 * 1024 * 1024;
const TEXT_WARNING: &str =
    "Indexed symbol text exceeds the analysis memory budget.";
const TIME_WARNING: &str =
    "Analysis reached its deadline; no partial architecture was inferred.";
const JSON_WARNING: &str = "The architecture response exceeded its memory budget; narrow the requested projection.";
type Result<T> = std::result::Result<T, i32>;

#[derive(Default)]
struct Group {
    id: String,
    label: String,
    test: bool,
    components: i32,
    members: i32,
    files: i32,
}
struct Graph<'a> {
    context: *mut std::ffi::c_void,
    db: &'a Connection,
    project: &'a CStr,
    control: &'a native::Control,
    nodes: Vec<Node>,
    names: Vec<[CString; 4]>,
    edges: Vec<Edge>,
    components: Vec<Component>,
    groups: Vec<Group>,
    totals: [i64; 3],
    accounted: i32,
    unmodeled: i32,
    relationships: i32,
    grouping_depth: i32,
    text: usize,
    limited: Option<&'static str>,
    scratch: ScratchBytes,
    response: render::Budget,
    evidence: evidence::Evidence,
}
impl<'a> Graph<'a> {
    fn new(
        db: &'a Connection,
        project: &'a CStr,
        control: &'a native::Control,
    ) -> Self {
        Self {
            context: std::ptr::null_mut(),
            db,
            project,
            control,
            nodes: Vec::new(),
            edges: Vec::new(),
            names: Vec::new(),
            components: Vec::new(),
            groups: Vec::new(),
            totals: [0; 3],
            accounted: 0,
            unmodeled: 0,
            relationships: 0,
            grouping_depth: 0,
            text: 0,
            limited: None,
            scratch: ScratchBytes::default(),
            response: render::Budget::default(),
            evidence: evidence::Evidence::default(),
        }
    }
    fn find(&self, id: i64) -> Option<usize> {
        self.nodes.binary_search_by_key(&id, |n| n.id).ok()
    }
    fn check(&self) -> Result<()> {
        if self.control.stopped() {
            Err(ERROR)
        } else {
            Ok(())
        }
    }
    fn component_id(&self, i: i32) -> String {
        if i < 0 {
            return String::new();
        }
        let id = format!(
            "component-{}",
            self.nodes[self.components[i as usize].root as usize].id
        );
        self.response.copy(&id);
        id
    }
    fn load(&mut self) -> Result<()> {
        let project = Param::Text(self.project.to_bytes());
        let o = &self.control.options;
        self.totals = self
            .db
            .query_row(COUNTS, [project], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?])
            })
            .optional()
            .map_err(|_| ERROR)?
            .ok_or(-2)?;
        if self.totals[0] > i64::from(o.nodes) {
            self.limited = Some(
                "Graph exceeds the node budget; no sampled architecture was inferred.",
            );
            return Ok(());
        }
        if self.totals[1] > i64::from(o.edges) {
            self.limited = Some(
                "Graph exceeds the edge budget; no sampled architecture was inferred.",
            );
            return Ok(());
        }
        let n = self.totals[0] as usize;
        let m = self.totals[1] as usize;
        self.nodes.try_reserve_exact(n).map_err(|_| ERROR)?;
        self.names.try_reserve_exact(n).map_err(|_| ERROR)?;
        self.edges.try_reserve_exact(m).map_err(|_| ERROR)?;
        self.scratch.add(
            n * (size_of::<Node>() + size_of::<[CString; 4]>())
                + m * size_of::<Edge>(),
        );
        let mut stmt = self.db.prepare(NODES).map_err(|_| ERROR)?;
        let mut rows = stmt.query([project]).map_err(|_| ERROR)?;
        while let Some(r) = rows.next().map_err(|_| ERROR)? {
            self.check()?;
            if self.nodes.len() >= n {
                return Err(ERROR);
            }
            let mut field = |i: usize| -> Result<CString> {
                let raw = r
                    .get_ref(i)
                    .map_err(|_| ERROR)?
                    .as_bytes_or_null()
                    .map_err(|_| ERROR)?
                    .unwrap_or_default();
                let raw = raw.split(|&b| b == 0).next().unwrap_or_default();
                self.text += raw.len() + 1;
                if self.text > TEXT {
                    self.limited = Some(TEXT_WARNING);
                    return Err(TEXT_LIMIT);
                }
                self.scratch.add(raw.len() + 1);
                CString::new(raw).map_err(|_| ERROR)
            };
            let fields = [field(1)?, field(2)?, field(3)?, field(4)?];
            let [name, qn, file, label] = fields.each_ref().map(|s| s.as_ptr());
            self.names.push(fields);
            self.nodes.push(Node {
                id: r.get(0).map_err(|_| ERROR)?,
                name,
                qn,
                file,
                label,
                line: integer(r, 5),
                end: integer(r, 6),
                component: -1,
                entry: integer(r, 7) != 0,
                test_property: integer(r, 8) != 0,
                ..Node::default()
            });
        }
        drop(rows);
        drop(stmt);
        let mut stmt = self.db.prepare(EDGES).map_err(|_| ERROR)?;
        let mut rows = stmt.query([project]).map_err(|_| ERROR)?;
        while let Some(r) = rows.next().map_err(|_| ERROR)? {
            self.check()?;
            let kind = r
                .get_ref(3)
                .map_err(|_| ERROR)?
                .as_bytes()
                .unwrap_or_default();
            let Some(kind) = TYPES
                .iter()
                .position(|s| s.as_bytes() == kind)
                .filter(|&i| i > 0)
            else {
                self.unmodeled += 1;
                continue;
            };
            let (Some(source), Some(target)) = (
                self.find(r.get(1).unwrap_or_default()),
                self.find(r.get(2).unwrap_or_default()),
            ) else {
                continue;
            };
            self.edges.push(Edge {
                id: r.get(0).map_err(|_| ERROR)?,
                source: source as i32,
                target: target as i32,
                kind: kind as i32,
            });
        }
        drop(rows);
        drop(stmt);
        self.components
            .resize(self.nodes.len(), Component::default());
        self.scratch.add(self.nodes.len() * size_of::<Component>());
        self.partition()
    }
}
fn integer(row: &rusqlite::Row<'_>, i: usize) -> i32 {
    use rusqlite::types::ValueRef;
    match row.get_ref(i) {
        Ok(ValueRef::Integer(v)) => v as i32,
        Ok(ValueRef::Real(v)) => v as i32,
        Ok(ValueRef::Text(v)) => std::str::from_utf8(v)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_default(),
        _ => 0,
    }
}
const COUNTS: &str = "SELECT (SELECT count(*) FROM nodes WHERE project=?1),(SELECT count(*) FROM edges WHERE project=?1),(SELECT count(*) FROM nodes WHERE project=?1 AND label='File') FROM projects WHERE name=?1";
const NODES: &str = "SELECT id,name,qualified_name,file_path,label,start_line,end_line,CASE WHEN json_valid(properties) THEN json_extract(properties,'$.is_entry_point') ELSE 0 END, CASE WHEN json_valid(properties) THEN json_extract(properties,'$.is_test') ELSE 0 END FROM nodes WHERE project=?1 ORDER BY id";
const EDGES: &str =
    "SELECT id,source_id,target_id,type FROM edges WHERE project=?1 ORDER BY id";
