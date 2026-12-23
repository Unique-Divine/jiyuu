//! Whether calls that the indexer could not resolve make a total unknown.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_int};

use super::Row;
use super::graph::Graph;
use crate::request::{Arguments, document, elements, integer};
use crate::snippet_window::response::native::{CoverageRow, Node};

/// Whether an unresolved call can add a callee, and whether one can add a
/// caller. A direction without rows was not requested. Without complete
/// records, every requested direction is unknown.
pub(super) fn find(
    graph: Graph<'_>,
    roots: &[Node],
    callees: Option<&Vec<Row<'_>>>,
    callers: Option<&Vec<Row<'_>>>,
) -> (bool, bool) {
    let read = || {
        if !graph.records_unresolved_calls() {
            return None;
        }
        let out = match callees {
            Some(rows) => leaves_calls_open(graph, &by_name(roots, rows))?,
            None => false,
        };
        let mut inbound = false;
        if let Some(rows) = callers {
            for qn in by_name(roots, rows).keys() {
                if graph.is_unresolved_candidate(qn)? {
                    inbound = true;
                    break;
                }
            }
        }
        Some((out, inbound))
    };
    read().unwrap_or((callees.is_some(), callers.is_some()))
}

/// The traced nodes of one direction. The last of two equal names wins.
fn by_name<'a>(
    roots: &'a [Node],
    rows: &[Row<'a>],
) -> HashMap<&'a CStr, &'a Node> {
    roots
        .iter()
        .chain(rows.iter().map(|row| row.node))
        .filter(|node| !node.qualified_name.is_null())
        .map(|node| (node.qn(), node))
        .collect()
}

/// Whether one of the `callers` has an unresolved call that can stay in the
/// project. `None` on a store error.
fn leaves_calls_open(
    graph: Graph<'_>,
    callers: &HashMap<&CStr, &Node>,
) -> Option<bool> {
    let mut files = HashSet::new();
    for caller in callers.values().filter(|node| !node.file_path.is_null()) {
        if !files.insert(caller.path()) {
            continue;
        }
        let rows = graph.unresolved_calls(caller.path());
        if !rows.complete {
            return None;
        }
        if rows.iter().any(|row| is_open(graph, callers, row)) {
            return Some(true);
        }
    }
    Some(false)
}

/// The call sites in one row of evidence, or `None` when it is not a JSON
/// array. A site that is not an object is `None`.
pub(super) fn sites(detail: &CStr) -> Option<Vec<Option<Arguments<'_>>>> {
    Some(
        elements(document(detail)?)?
            .into_iter()
            .map(|site| serde_json::from_str(site.get()).ok())
            .collect(),
    )
}

fn is_open(
    graph: Graph<'_>,
    callers: &HashMap<&CStr, &Node>,
    row: &CoverageRow,
) -> bool {
    let Some(sites) = sites(row.detail_text()) else {
        return true;
    };
    sites.iter().any(|site| {
        let Some(site) = site else {
            return true;
        };
        if super::flag(site, "truncated") {
            return true;
        }
        let caller = site.string("caller");
        let Some(node) =
            caller.as_deref().and_then(|caller| callers.get(caller))
        else {
            return false;
        };
        let line = site.get("line").and_then(integer).unwrap_or(0) as c_int;
        node.path() == row.file()
            && (line <= 0 || (node.start_line..=node.end_line).contains(&line))
            && can_target_project(graph, site.string("leaf").as_deref())
    })
}

/// Whether a callee name has a definition in the project. A failed lookup
/// cannot rule one out.
fn can_target_project(graph: Graph<'_>, name: Option<&CStr>) -> bool {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return true;
    };
    let nodes = graph.nodes_by_name(name);
    !nodes.complete
        || nodes.iter().any(|node| {
            !node.label.is_null()
                && !matches!(
                    node.label_text().to_bytes(),
                    b"File"
                        | b"Folder"
                        | b"Project"
                        | b"Module"
                        | b"Package"
                        | b"Section"
                )
        })
}
