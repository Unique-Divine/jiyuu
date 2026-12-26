//! Tool detect_changes: what changed since a revision, and what depends on it.
//!
//! This file selects the changed definitions and reads their impact from the
//! store of the request.

mod arguments;
mod cursor;
mod git;
pub(crate) mod handler;
pub(crate) mod native;
mod render;
mod snapshot;
mod test_config;

use std::ffi::{CStr, CString, c_int};

use crate::mcp_impact_graph::Node;
use native::{GraphRequest, Impact, NodeHop, in_hunks, is_test};

const MODULE_CAP: usize = 256;
const SEED_ERROR: &CStr =
    c"seed_collection_failed: no partial answer is returned";
const WALK_ERROR: &CStr = c"impact_walk_failed: the impact walk could not be completed — no partial answer is returned; rerun, or drop edge_types, fixpoint and via for the bounded default traversal";

fn seedable(node: &&Node) -> bool {
    !node.label.is_null()
        && !matches!(
            node.label().to_bytes(),
            b"File"
                | b"Folder"
                | b"Project"
                | b"Module"
                | b"Package"
                | b"Section"
        )
}

/// A changed definition.
struct Seed {
    qn: CString,
    file: CString,
    label: CString,
    start: c_int,
    end: c_int,
    /// The change touches its lines, not only its file.
    hunk: bool,
}

impl Seed {
    fn order(&self) -> (&CStr, &CStr, c_int, c_int, &CStr) {
        (&self.qn, &self.file, self.start, self.end, &self.label)
    }

    fn reason(&self) -> &'static CStr {
        if self.hunk { c"hunk" } else { c"whole_file" }
    }
}

/// How many impacted definitions each module has. A module is the first two
/// parts of a path.
#[derive(Default)]
struct Modules {
    rows: Vec<(CString, c_int)>,
    /// Definitions in modules past the first [`MODULE_CAP`].
    overflow: c_int,
}

fn module_key(path: &[u8]) -> &[u8] {
    if path.is_empty() {
        return b"(root)";
    }
    let second_slash =
        path.iter().enumerate().filter(|&(_, b)| *b == b'/').nth(1);
    &path[..second_slash.map_or(path.len(), |(position, _)| position)]
}

impl Modules {
    fn collect(impact: &[NodeHop]) -> Self {
        let mut modules = Self::default();
        for row in impact {
            let key = module_key(row.node.file_path().to_bytes());
            let known = modules
                .rows
                .iter_mut()
                .find(|(name, _)| name.to_bytes() == key);
            if let Some((_, count)) = known {
                *count += 1;
            } else if modules.rows.len() < MODULE_CAP {
                let name = CString::new(key).expect("C strings have no NUL");
                modules.rows.push((name, 1));
            } else {
                modules.overflow += 1;
            }
        }
        modules
    }
}

#[derive(Default)]
struct Graph {
    /// Empty unless the request lists them.
    seeds: Vec<Seed>,
    seed_count: usize,
    impact: Impact,
    modules: Modules,
}

impl Graph {
    fn read(request: &GraphRequest<'_>) -> Result<Self, &'static CStr> {
        let mut graph = Self::default();
        let ids = graph.collect_seeds(request).map_err(|()| SEED_ERROR)?;
        graph.seed_count = ids.len();
        graph.impact = request.traverse(&ids).map_err(|()| WALK_ERROR)?;
        graph.modules = Modules::collect(graph.impact.rows());
        Ok(graph)
    }

    fn collect_seeds(
        &mut self,
        request: &GraphRequest<'_>,
    ) -> Result<Vec<i64>, ()> {
        let mut ids = Vec::new();
        for file in request.files {
            let nodes = request.nodes(file)?;
            if request.product_config.is_some_and(|c| c.is_test_file(file)) {
                continue;
            }
            let candidates = nodes.iter().filter(seedable);
            // Probe before filtering test symbols. A test-only hunk must not
            // fall back to the untouched product definitions in the file.
            let scoped = candidates
                .clone()
                .any(|node| in_hunks(node, request.hunks, file));
            for node in candidates {
                if (scoped && !in_hunks(node, request.hunks, file))
                    || (request.product_config.is_some() && is_test(node))
                {
                    continue;
                }
                ids.push(node.id);
                if request.list_seeds {
                    self.seeds.push(Seed {
                        qn: node.qualified_name().to_owned(),
                        file: node.file_path().to_owned(),
                        label: node.label().to_owned(),
                        start: node.start_line,
                        end: node.end_line,
                        hunk: scoped,
                    });
                }
            }
        }
        self.seeds
            .sort_unstable_by(|a, b| a.order().cmp(&b.order()));
        Ok(ids)
    }

    /// Sorted by distance.
    fn impacted(&self) -> &[NodeHop] {
        self.impact.rows()
    }

    /// The traversal stopped at its limit, so the totals are lower bounds.
    fn saturated(&self) -> bool {
        self.impact.saturated()
    }

    fn via(&self, id: i64) -> (&CStr, &CStr) {
        self.impact.via(id)
    }
}
