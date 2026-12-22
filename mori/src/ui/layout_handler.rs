//! `GET /api/layout`: the graph, one region of it, or the region level.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::value::RawValue;

use crate::ui_handler::{
    HttpError, MAX_PROJECT_NAME, Query, QueryStore, Responder, cache_path,
};
use crate::ui_http_transport::Reply;
use crate::ui_layout::{
    self as layout, EdgeJson, Layout, NodeJson, Raw, connection, read_rows,
    text, to_json,
};
use crate::ui_layout_regions as regions;

const MAX_LINKED: usize = 16;
/// Least distance between the primary graph and a satellite, and the gap
/// added to their radii.
const GALAXY_SPACING: f64 = 600.0;
const GALAXY_PAD: f64 = 400.0;
/// Not `TAU`: clients see offsets in full, and these digits are the old ones.
#[allow(clippy::approx_constant)]
const FULL_TURN: f64 = 2.0 * 3.14159265358979;

const LAYOUT_FAILED: HttpError = HttpError(500, "layout computation failed");
const WRITE_FAILED: HttpError = HttpError(500, "JSON write failed");

unsafe extern "C" {
    fn cbm_cross_repo_status_json(
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_free(class: c_int, block: *mut c_void);
}

#[derive(Serialize)]
struct Document<'a> {
    nodes: Vec<NodeJson<'a>>,
    edges: Vec<EdgeJson<'a>>,
    total_nodes: c_int,
    #[serde(skip_serializing_if = "Option::is_none")]
    missed_graph: Option<Missed<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cross_repo: Option<Box<RawValue>>,
    linked_projects: Vec<Linked<'a>>,
}

/// The files the indexer could not fully cover, beside the code graph.
#[derive(Serialize)]
struct Missed<'a> {
    nodes: Vec<NodeJson<'a>>,
    edges: Vec<EdgeJson<'a>>,
    offset: Offset,
}

#[derive(Serialize)]
struct Linked<'a> {
    project: &'a str,
    nodes: Vec<NodeJson<'a>>,
    edges: Vec<EdgeJson<'a>>,
    offset: Offset,
    cross_edges: &'a [CrossEdge],
}

#[derive(Serialize)]
struct Offset {
    x: f64,
    y: f64,
    z: f64,
}

/// From a node of the primary graph to a node of the linked graph.
#[derive(Serialize)]
struct CrossEdge {
    source: i64,
    target: i64,
    r#type: String,
}

/// A linked project that has an index, and its place around the circle.
struct Satellite {
    project: String,
    angle: f64,
    layout: Layout,
    cross_edges: Vec<CrossEdge>,
}

/// Center distance that keeps two clusters apart.
fn distance(primary: f64, satellite: f64) -> f64 {
    (primary + satellite + GALAXY_PAD).max(GALAXY_SPACING)
}

/// Distinct targets of the project's cross-repo edges.
fn linked_projects(db: &Connection, project: &CStr) -> Vec<CString> {
    db.prepare(
        "SELECT DISTINCT json_extract(properties, '$.target_project') FROM edges
         WHERE project = ?1 AND type LIKE 'CROSS_%'
         AND json_extract(properties, '$.target_project') IS NOT NULL",
    )
    .and_then(|mut statement| {
        Ok(read_rows(statement.query([Raw(project)])?, |row| {
            Ok(text(row, 0))
        }))
    })
    .unwrap_or_default()
    .into_iter()
    .flatten()
    .filter(|target| !target.is_empty())
    .take(MAX_LINKED)
    .collect()
}

/// A cross-repo edge ends at a Route in its own store. The linked store has
/// the same Route under the same qualified name.
fn cross_edges(
    db: &Connection,
    project: &CStr,
    linked_db: &Connection,
    linked: &CStr,
) -> Result<Vec<CrossEdge>, HttpError> {
    let edges = db
        .prepare(
            "SELECT e.source_id, e.type, n.qualified_name
             FROM edges e JOIN nodes n
               ON n.id = e.target_id AND n.project = e.project
             WHERE e.project = ?1 AND e.type LIKE 'CROSS_%'
               AND json_extract(e.properties, '$.target_project') = ?2
               AND n.qualified_name IS NOT NULL",
        )
        .and_then(|mut statement| {
            let rows = statement.query([Raw(project), Raw(linked)])?;
            Ok(read_rows(rows, |row| {
                Ok((row.get(0)?, text(row, 1), text(row, 2)))
            }))
        })
        .unwrap_or_default();
    let Ok(mut lookup) = linked_db
        .prepare("SELECT id FROM nodes WHERE qualified_name = ?1 LIMIT 1")
    else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for (source, kind, name) in edges {
        let (Some(kind), Some(name)) = (kind, name) else {
            continue;
        };
        let Ok(target) = lookup.query_row([Raw(&name)], |row| row.get(0)) else {
            continue;
        };
        found.push(CrossEdge {
            source,
            target,
            r#type: kind.into_string().map_err(|_| WRITE_FAILED)?,
        });
    }
    Ok(found)
}

fn satellites(
    cache: &Path,
    db: &Connection,
    project: &CStr,
    targets: Vec<CString>,
    max_nodes: c_int,
) -> Result<Vec<Satellite>, HttpError> {
    let count = targets.len();
    let mut satellites = Vec::new();
    for (slot, target) in targets.into_iter().enumerate() {
        let Ok(store) = QueryStore::open_project(cache, &target) else {
            continue;
        };
        // SAFETY: the store outlives this connection.
        let Some(linked_db) = (unsafe { connection(store.as_ptr()) }) else {
            continue;
        };
        satellites.push(Satellite {
            angle: FULL_TURN * slot as f64 / count as f64,
            layout: layout::compute(&linked_db, &target, max_nodes),
            cross_edges: cross_edges(db, project, &linked_db, &target)?,
            project: target.into_string().map_err(|_| WRITE_FAILED)?,
        });
    }
    Ok(satellites)
}

/// The last cross-repo run, so an empty list of linked projects can be told
/// apart from a run that never happened.
fn cross_repo_status(
    store: &QueryStore,
    project: &CStr,
) -> Option<Box<RawValue>> {
    // SAFETY: the store and name are live. The callee returns null or a
    // NUL-terminated string in CBM_MEM_CLASS_OTHER, released here.
    let json = unsafe {
        let json = cbm_cross_repo_status_json(store.as_ptr(), project.as_ptr());
        if json.is_null() {
            return None;
        }
        let copy = CStr::from_ptr(json).to_owned();
        cbm_free(0, json.cast());
        copy
    };
    RawValue::from_string(json.into_string().ok()?).ok()
}

fn reply(cache: &Path, query: Query<'_>) -> Result<Vec<u8>, HttpError> {
    let project = query
        .text(b"project", MAX_PROJECT_NAME)
        .ok_or(HttpError(400, "missing project parameter"))?;
    let max_nodes = query.number(b"max_nodes", 31).unwrap_or(0) as c_int;
    let is = |key, value| query.text(key, 31).as_deref() == Some(value);
    let missed = is(b"graph", c"missed");

    let store = QueryStore::open_project(cache, &project)?;
    // SAFETY: the store outlives this connection.
    let db = unsafe { connection(store.as_ptr()) }.ok_or(LAYOUT_FAILED)?;

    if !missed && is(b"level", c"regions") {
        return regions::json(&db, &project)
            .ok_or(HttpError(500, "region computation failed"));
    }
    if let Some(region) = scope_region(query)?
        && !missed
    {
        return regions::compute_region(&db, &project, region, max_nodes)
            .map(|layout| layout.json())
            .ok_or(HttpError(404, "unknown region"));
    }

    // Missed files live in a shadow project of the same database.
    let mut shadow = project.to_bytes().to_vec();
    shadow.extend_from_slice(b"::missed");
    let shadow = CString::new(shadow).map_err(|_| LAYOUT_FAILED)?;
    let scoped = if missed { &shadow } else { &project };
    let primary = layout::compute(&db, scoped, max_nodes);
    let targets = linked_projects(&db, &project);
    if missed && targets.is_empty() {
        return Ok(primary.json());
    }

    let radius = primary.radius();
    let missed_layout = (!missed)
        .then(|| layout::compute(&db, &shadow, 0))
        .filter(|layout| !layout.nodes.is_empty());
    let satellites = satellites(cache, &db, &project, targets, max_nodes)?;
    let document = Document {
        nodes: primary.nodes_json(),
        edges: primary.edges_json(),
        total_nodes: primary.total_nodes,
        missed_graph: missed_layout.as_ref().map(|layout| Missed {
            nodes: layout.nodes_json(),
            edges: layout.edges_json(),
            // Satellites spread from +X, so they reach -Y last.
            offset: Offset {
                x: 0.0,
                y: -distance(radius, layout.radius()),
                z: 0.0,
            },
        }),
        cross_repo: cross_repo_status(&store, &project),
        linked_projects: satellites
            .iter()
            .map(|satellite| {
                let distance = distance(radius, satellite.layout.radius());
                Linked {
                    project: &satellite.project,
                    nodes: satellite.layout.nodes_json(),
                    edges: satellite.layout.edges_json(),
                    offset: Offset {
                        x: satellite.angle.cos() * distance,
                        y: satellite.angle.sin() * distance,
                        z: 0.0,
                    },
                    cross_edges: &satellite.cross_edges,
                }
            })
            .collect(),
    };
    Ok(to_json(&document, false))
}

/// The region in `scope=region:<id>`. Other scopes are ignored.
fn scope_region(query: Query<'_>) -> Result<Option<usize>, HttpError> {
    let Some(scope) = query.text(b"scope", 63) else {
        return Ok(None);
    };
    let Some(id) = scope.to_bytes_with_nul().strip_prefix(b"region:") else {
        return Ok(None);
    };
    // SAFETY: the suffix keeps the terminator. atoi reads a decimal prefix.
    let id = unsafe { libc::atoi(id.as_ptr().cast()) };
    usize::try_from(id)
        .map(Some)
        .map_err(|_| HttpError(400, "invalid scope"))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_ui_layout_reply(
    cache: *const c_char,
    query: *const c_char,
    reply_fn: Reply,
    context: *mut c_void,
    headers: *const c_char,
    deadline_ms: c_int,
) {
    // SAFETY: the dispatcher owns the headers and reply context, and lends the
    // cache path and query as NUL-terminated strings, until this returns.
    let (responder, cache, query) = unsafe {
        (
            Responder::new(reply_fn, context, headers, deadline_ms),
            CStr::from_ptr(cache),
            CStr::from_ptr(query),
        )
    };
    responder.run(LAYOUT_FAILED, || {
        let cache = cache_path(cache).ok_or(LAYOUT_FAILED)?;
        reply(cache, Query(query.to_bytes()))
    });
}
