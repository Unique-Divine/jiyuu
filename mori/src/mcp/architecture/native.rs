//! Reads through the store, and the rows it returns.

use crate::store_api;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

use super::report::{Cell, Report};
use crate::ffi_output::{self, c_str};
use crate::mcp_impact_graph::Node;
use crate::request::{Reply, Request, Store, lend, optional};

const OK: c_int = 0;
const MEM_CLASS_OTHER: c_int = 0;
const MAX_CALL_EDGES: c_int = 400_000;

use crate::store_architecture_ffi::Output as ArchitectureInfo;
pub(crate) use crate::store_schema_ffi::Entry as CountRow;
use crate::store_schema_ffi::Schema as SchemaInfo;

/// # Safety
/// `data` holds `count` initialized rows that live for `'a`, unless `count`
/// is 0.
unsafe fn view<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    match usize::try_from(count) {
        // SAFETY: The caller supplies the live rows.
        Ok(count) if count > 0 => unsafe { slice::from_raw_parts(data, count) },
        _ => &[],
    }
}

impl CountRow {
    pub(crate) fn name(&self) -> &CStr {
        // SAFETY: The schema owns every name for the row's lifetime.
        unsafe { optional(self.name) }.unwrap_or(c"")
    }
    pub(crate) fn properties(&self) -> impl Iterator<Item = &CStr> {
        // SAFETY: The schema owns the entire property list.
        unsafe {
            view(self.props.items, self.props.len)
                .iter()
                .map(|&p| optional(p).unwrap_or(c""))
        }
    }
}
pub(crate) struct Schema(SchemaInfo);

impl Schema {
    /// Label and type counts, without the property keys: finding those reads
    /// every row.
    pub(crate) fn read(
        store: &Store<'_>,
        project: &CStr,
        path: Option<&CStr>,
    ) -> Self {
        Self::fill(store, project, path).1
    }

    /// As `read`, or `None` when the index cannot be read.
    pub(crate) fn try_read(store: &Store<'_>, project: &CStr) -> Option<Self> {
        let (status, schema) = Self::fill(store, project, None);
        (status == OK).then_some(schema)
    }

    fn fill(
        store: &Store<'_>,
        project: &CStr,
        path: Option<&CStr>,
    ) -> (c_int, Self) {
        // SAFETY: Zero is a valid empty value of every field. The store fills the
        // struct or leaves it empty.
        unsafe {
            let mut info: SchemaInfo = std::mem::zeroed();
            ffi_output::written(&info, 1);
            let status = store_api::get_schema_counts_scoped(
                store.as_ptr(),
                c_str(project),
                path.map_or(ptr::null(), c_str),
                &mut info,
            );
            (status, Self(info))
        }
    }

    /// Counts with the property keys of each label and type.
    pub(crate) fn read_with_properties(
        store: &Store<'_>,
        project: &CStr,
    ) -> Self {
        // SAFETY: As in `read`.
        unsafe {
            let mut info: SchemaInfo = std::mem::zeroed();
            ffi_output::written(&info, 1);
            store_api::get_schema(store.as_ptr(), c_str(project), &mut info);
            Self(info)
        }
    }

    pub(crate) fn node_labels(&self) -> &[CountRow] {
        // SAFETY: The store allocated the rows, and Drop frees them.
        unsafe { view(self.0.labels.items, self.0.labels.len) }
    }

    pub(crate) fn edge_types(&self) -> &[CountRow] {
        // SAFETY: The store allocated the rows, and Drop frees them.
        unsafe { view(self.0.types.items, self.0.types.len) }
    }

    pub(super) fn patterns(&self) -> Vec<&CStr> {
        // SAFETY: The store allocated the rows, and Drop frees them.
        unsafe {
            view(self.0.patterns.items, self.0.patterns.len)
                .iter()
                .map(|&p| optional(p).unwrap_or(c""))
                .collect()
        }
    }
}

impl Drop for Schema {
    fn drop(&mut self) {
        // SAFETY: The store filled the struct and owns its allocations.
        unsafe { store_api::schema_free(&mut self.0) };
    }
}

pub(super) struct Architecture(ArchitectureInfo);

impl Architecture {
    pub(super) fn read(
        store: &Store<'_>,
        project: &CStr,
        path: Option<&CStr>,
        aspects: &[&CStr],
    ) -> Self {
        let aspects: Vec<_> = aspects.iter().map(|name| c_str(name)).collect();
        let (names, count) = lend(&aspects);
        // SAFETY: Zero is a valid empty value of every field. The store fills the
        // sections it can read, and the names outlive the call.
        unsafe {
            let mut info: ArchitectureInfo = std::mem::zeroed();
            ffi_output::written(&info, 1);
            store_api::get_architecture(
                store.as_ptr(),
                c_str(project),
                path.map_or(ptr::null(), c_str),
                names,
                count,
                &mut info,
            );
            Self(info)
        }
    }

    /// Add a table for each section with rows.
    pub(super) fn report(&self, report: &mut Report) {
        let info = &self.0;
        // SAFETY: Each string read below belongs to this borrowed report.
        let text = |p| unsafe { optional(p) }.unwrap_or(c"");
        let cell = |p| Cell::Text(text(p));
        // SAFETY: The store allocated every array, and Drop frees them.
        let (languages, packages, entry_points, routes, hotspots) = unsafe {
            (
                view(info.languages, info.counts[0]),
                view(info.packages, info.counts[1]),
                view(info.entries, info.counts[2]),
                view(info.routes, info.counts[3]),
                view(info.hotspots, info.counts[4]),
            )
        };
        // SAFETY: As above.
        let (boundaries, layers, clusters, file_tree) = unsafe {
            (
                view(info.boundaries, info.counts[5]),
                view(info.layers, info.counts[7]),
                view(info.clusters, info.counts[8]),
                view(info.tree, info.counts[9]),
            )
        };
        report.section(c"languages", [c"language", c"files"], languages, |r| {
            [cell(r.names[0]), Cell::Int(r.counts[0])]
        });
        report.section(
            c"packages",
            [c"name", c"nodes", c"fan_in", c"fan_out"],
            packages,
            |row| {
                [
                    cell(row.names[0]),
                    Cell::Int(row.counts[0]),
                    Cell::Int(row.counts[1]),
                    Cell::Int(row.counts[2]),
                ]
            },
        );
        // Only the qualified name: the short one is its last segment.
        report.section(c"entry_points", [c"qn", c"file"], entry_points, |r| {
            [cell(r.names[1]), cell(r.names[2])]
        });
        report.section(
            c"routes",
            [c"method", c"path", c"handler"],
            routes,
            |row| [cell(row.names[0]), cell(row.names[1]), cell(row.names[2])],
        );
        report.section(c"hotspots", [c"qn", c"fan_in"], hotspots, |row| {
            [cell(row.names[1]), Cell::Int(row.counts[0])]
        });
        report.section(
            c"boundaries",
            [c"from", c"to", c"calls"],
            boundaries,
            |row| {
                [
                    cell(row.names[0]),
                    cell(row.names[1]),
                    Cell::Int(row.counts[0]),
                ]
            },
        );
        report.section(
            c"layers",
            [c"name", c"layer", c"reason"],
            layers,
            |row| [cell(row.names[0]), cell(row.names[1]), cell(row.names[2])],
        );
        report.section(
            c"clusters",
            [
                c"id",
                c"label",
                c"members",
                c"cohesion",
                c"top_nodes",
                c"packages",
                c"edge_types",
            ],
            clusters,
            |row| {
                // SAFETY: The store allocated the name lists with the cluster.
                let [top_nodes, packages, edge_types] = unsafe {
                    [
                        view(row.top.items, row.top.n),
                        view(row.packages.items, row.packages.n),
                        view(row.kinds.items, row.kinds.n),
                    ]
                }
                .map(|names| {
                    Cell::List(names.iter().map(|&p| text(p)).collect())
                });
                [
                    Cell::Int(row.id),
                    cell(row.label),
                    Cell::Int(row.members),
                    Cell::Real(row.cohesion),
                    top_nodes,
                    packages,
                    edge_types,
                ]
            },
        );
        report.paths(
            c"file_tree",
            [c"path", c"type", c"children"],
            file_tree,
            |row| {
                [
                    cell(row.names[0]),
                    cell(row.names[1]),
                    Cell::Int(row.counts[0]),
                ]
            },
        );
    }
}

impl Drop for Architecture {
    fn drop(&mut self) {
        // SAFETY: The store filled the struct and owns its allocations.
        unsafe { store_api::architecture_free(&mut self.0) };
    }
}

/// Nodes and edges of the project, under `path` when it names a directory.
pub(super) fn counts(
    store: &Store<'_>,
    project: &CStr,
    path: Option<&CStr>,
) -> [c_int; 2] {
    let (project, path) = (c_str(project), path.map_or(ptr::null(), c_str));
    // SAFETY: Both strings outlive the calls, which accept a NULL path.
    unsafe {
        [
            store_api::count_nodes_scoped(store.as_ptr(), project, path),
            store_api::count_edges_scoped(store.as_ptr(), project, path),
        ]
    }
}

/// The directory prefix that the store matches, or `None` when `path` does
/// not limit the report.
pub(super) fn normalized(path: &CStr) -> Option<CString> {
    let mut out = vec![0_u8; path.count_bytes() + 2];
    ffi_output::bytes(&out);
    // SAFETY: C writes a terminated string of at most out.len() bytes.
    let scoped = unsafe {
        store_api::normalize_arch_path(
            c_str(path),
            out.as_mut_ptr().cast(),
            out.len(),
        )
    };
    scoped
        .then(|| CStr::from_bytes_until_nul(&out).ok().map(CStr::to_owned))
        .flatten()
}

/// Calls between functions, as parallel arrays of node IDs.
pub(super) struct CallEdges {
    sources: *mut i64,
    targets: *mut i64,
    count: c_int,
    truncated: bool,
}

impl CallEdges {
    pub(super) fn read(store: &Store<'_>, project: &CStr) -> Option<Self> {
        let mut edges = Self {
            sources: ptr::null_mut(),
            targets: ptr::null_mut(),
            count: 0,
            truncated: false,
        };
        // SAFETY: C writes all four outputs, also when it fails.
        let status = unsafe {
            store_api::fetch_call_edges(
                store.as_ptr(),
                c_str(project),
                MAX_CALL_EDGES,
                &mut edges.sources,
                &mut edges.targets,
                &mut edges.count,
                &mut edges.truncated,
            )
        };
        (status == OK).then_some(edges)
    }

    pub(super) fn sources(&self) -> &[i64] {
        // SAFETY: The store allocated count IDs, and Drop frees them.
        unsafe { view(self.sources, self.count) }
    }

    pub(super) fn targets(&self) -> &[i64] {
        // SAFETY: The store allocated count IDs, and Drop frees them.
        unsafe { view(self.targets, self.count) }
    }

    pub(super) fn len(&self) -> c_int {
        self.count
    }

    pub(super) fn truncated(&self) -> bool {
        self.truncated
    }
}

impl Drop for CallEdges {
    fn drop(&mut self) {
        // SAFETY: The store allocated both arrays, or they are NULL.
        unsafe { store_api::free_call_edges(self.sources, self.targets) };
    }
}

/// The qualified name of a node, or `#ID` for a node that is gone.
pub(super) fn qualified_name(store: &Store<'_>, id: i64) -> CString {
    let mut node = Node::default();
    // SAFETY: The store fills the node with owned strings or leaves it empty, and the
    // free function accepts both. The name is copied before that.
    let name = unsafe {
        ffi_output::written(&node, 1);
        let status =
            store_api::find_node_by_id(store.as_ptr().cast(), id, &mut node);
        let name = (status == OK)
            .then(|| optional(node.qualified_name).map(CStr::to_owned))
            .flatten();
        cbm_node_free_fields(&mut node);
        name
    };
    name.unwrap_or_else(|| {
        CString::new(format!("#{id}")).expect("digits have no NUL")
    })
}

/// Start or poll the background analysis behind aspect system_structure.
pub(super) fn system_structure(
    request: &Request<'_>,
    store: &Store<'_>,
    project: &CStr,
    entry: i64,
    target: i64,
    generation: Option<&CStr>,
    evidence: bool,
) -> Reply {
    // SAFETY: The server owns its jobs and the strings outlive the call. C
    // returns an owned string of memory class OTHER, or NULL.
    unsafe {
        let json = cbm_architecture_jobs_request_query(
            cbm_mcp_architecture_jobs(request.server()),
            store.as_ptr(),
            c_str(project),
            entry,
            target,
            generation.map_or(ptr::null(), c_str),
            evidence,
        );
        let reply = match optional(json) {
            Some(json) => Reply::text(json),
            None => Reply::error(c"Architecture request allocation failed."),
        };
        cbm_free(MEM_CLASS_OTHER, json.cast());
        reply
    }
}

unsafe extern "C" {
    fn cbm_node_free_fields(node: *mut Node);
    fn cbm_mcp_architecture_jobs(server: *mut c_void) -> *mut c_void;
    fn cbm_architecture_jobs_request_query(
        jobs: *mut c_void,
        store: *mut c_void,
        project: *const c_char,
        entry_node_id: i64,
        target_node_id: i64,
        expected_generation: *const c_char,
        include_behavior_evidence: bool,
    ) -> *mut c_char;
    fn cbm_free(class: c_int, block: *mut c_void);
}
