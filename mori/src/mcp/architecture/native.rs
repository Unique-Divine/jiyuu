//! Reads through the C store, and the rows it returns.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

use super::report::{Cell, Report};
use crate::ffi_output::{self, c_str};
use crate::mcp_impact_graph::{self, Node};
use crate::request::{Reply, Request, Store, lend, optional};

const OK: c_int = 0;
const MEM_CLASS_OTHER: c_int = 0;
const MAX_CALL_EDGES: c_int = 400_000;

/// A string that a C row owns. Only C creates one.
#[repr(transparent)]
pub(crate) struct Text(*const c_char);

impl Text {
    pub(crate) fn get(&self) -> &CStr {
        // SAFETY: The row that owns the string is borrowed with it.
        unsafe { optional(self.0) }.unwrap_or(c"")
    }

    pub(super) fn cell(&self) -> Cell<'_> {
        Cell::Text(self.get())
    }
}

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

#[repr(C)]
pub(crate) struct CountRow {
    pub(crate) name: Text,
    pub(crate) count: c_int,
    properties: *const Text,
    property_count: c_int,
}

impl CountRow {
    pub(crate) fn properties(&self) -> &[Text] {
        // SAFETY: The schema owns the keys with the row.
        unsafe { view(self.properties, self.property_count) }
    }
}

/// Mirrors cbm_schema_info_t.
#[repr(C)]
struct SchemaInfo {
    node_labels: *const CountRow,
    node_label_count: c_int,
    edge_types: *const CountRow,
    edge_type_count: c_int,
    patterns: *const Text,
    pattern_count: c_int,
    sample_funcs: *const c_void,
    sample_func_count: c_int,
    sample_classes: *const c_void,
    sample_class_count: c_int,
    sample_qns: *const c_void,
    sample_qn_count: c_int,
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
        // SAFETY: Zero is a valid empty value of every field. C fills the
        // struct or leaves it empty.
        unsafe {
            let mut info: SchemaInfo = std::mem::zeroed();
            ffi_output::written(&info, 1);
            let status = cbm_store_get_schema_counts_scoped(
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
            cbm_store_get_schema(store.as_ptr(), c_str(project), &mut info);
            Self(info)
        }
    }

    pub(crate) fn node_labels(&self) -> &[CountRow] {
        // SAFETY: C allocated the rows, and Drop frees them.
        unsafe { view(self.0.node_labels, self.0.node_label_count) }
    }

    pub(crate) fn edge_types(&self) -> &[CountRow] {
        // SAFETY: C allocated the rows, and Drop frees them.
        unsafe { view(self.0.edge_types, self.0.edge_type_count) }
    }

    pub(super) fn patterns(&self) -> &[Text] {
        // SAFETY: C allocated the rows, and Drop frees them.
        unsafe { view(self.0.patterns, self.0.pattern_count) }
    }
}

impl Drop for Schema {
    fn drop(&mut self) {
        // SAFETY: C filled the struct and owns its allocations.
        unsafe { cbm_store_schema_free(&mut self.0) };
    }
}

#[repr(C)]
struct Language {
    language: Text,
    files: c_int,
}

#[repr(C)]
struct Package {
    name: Text,
    nodes: c_int,
    fan_in: c_int,
    fan_out: c_int,
}

#[repr(C)]
struct EntryPoint {
    name: Text,
    qualified_name: Text,
    file: Text,
}

#[repr(C)]
struct Route {
    method: Text,
    path: Text,
    handler: Text,
}

#[repr(C)]
struct Hotspot {
    name: Text,
    qualified_name: Text,
    fan_in: c_int,
}

#[repr(C)]
struct Boundary {
    from: Text,
    to: Text,
    calls: c_int,
}

#[repr(C)]
struct Layer {
    name: Text,
    layer: Text,
    reason: Text,
}

#[repr(C)]
struct Cluster {
    id: c_int,
    label: Text,
    members: c_int,
    cohesion: f64,
    top_nodes: *const Text,
    top_node_count: c_int,
    packages: *const Text,
    package_count: c_int,
    edge_types: *const Text,
    edge_type_count: c_int,
}

#[repr(C)]
struct TreeEntry {
    path: Text,
    kind: Text,
    children: c_int,
}

/// Mirrors cbm_architecture_info_t.
#[repr(C)]
struct ArchitectureInfo {
    languages: *const Language,
    packages: *const Package,
    entry_points: *const EntryPoint,
    routes: *const Route,
    hotspots: *const Hotspot,
    boundaries: *const Boundary,
    // The store never fills this one.
    services: *const c_void,
    layers: *const Layer,
    clusters: *const Cluster,
    file_tree: *const TreeEntry,
    language_count: c_int,
    package_count: c_int,
    entry_point_count: c_int,
    route_count: c_int,
    hotspot_count: c_int,
    boundary_count: c_int,
    service_count: c_int,
    layer_count: c_int,
    cluster_count: c_int,
    file_tree_count: c_int,
}

// Keep in sync with the graph tool ABI assertions in tests/test_mcp.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<CountRow>() == 32);
    assert!(size_of::<SchemaInfo>() == 96);
    assert!(offset_of!(SchemaInfo, patterns) == 32);
    assert!(size_of::<Language>() == 16);
    assert!(size_of::<Package>() == 24);
    assert!(size_of::<EntryPoint>() == 24);
    assert!(size_of::<Route>() == 24);
    assert!(size_of::<Hotspot>() == 24);
    assert!(size_of::<Boundary>() == 24);
    assert!(size_of::<Layer>() == 24);
    assert!(size_of::<Cluster>() == 80);
    assert!(offset_of!(Cluster, cohesion) == 24);
    assert!(size_of::<TreeEntry>() == 24);
    assert!(size_of::<ArchitectureInfo>() == 120);
    assert!(offset_of!(ArchitectureInfo, language_count) == 80);
    assert!(offset_of!(ArchitectureInfo, file_tree_count) == 116);
};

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
        // SAFETY: Zero is a valid empty value of every field. C fills the
        // sections it can read, and the names outlive the call.
        unsafe {
            let mut info: ArchitectureInfo = std::mem::zeroed();
            ffi_output::written(&info, 1);
            cbm_store_get_architecture(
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
        // SAFETY: C allocated every array, and Drop frees them.
        let (languages, packages, entry_points, routes, hotspots) = unsafe {
            (
                view(info.languages, info.language_count),
                view(info.packages, info.package_count),
                view(info.entry_points, info.entry_point_count),
                view(info.routes, info.route_count),
                view(info.hotspots, info.hotspot_count),
            )
        };
        // SAFETY: As above.
        let (boundaries, layers, clusters, file_tree) = unsafe {
            (
                view(info.boundaries, info.boundary_count),
                view(info.layers, info.layer_count),
                view(info.clusters, info.cluster_count),
                view(info.file_tree, info.file_tree_count),
            )
        };
        report.section(c"languages", [c"language", c"files"], languages, |r| {
            [r.language.cell(), Cell::Int(r.files)]
        });
        report.section(
            c"packages",
            [c"name", c"nodes", c"fan_in", c"fan_out"],
            packages,
            |row| {
                [
                    row.name.cell(),
                    Cell::Int(row.nodes),
                    Cell::Int(row.fan_in),
                    Cell::Int(row.fan_out),
                ]
            },
        );
        // Only the qualified name: the short one is its last segment.
        report.section(c"entry_points", [c"qn", c"file"], entry_points, |r| {
            [r.qualified_name.cell(), r.file.cell()]
        });
        report.section(
            c"routes",
            [c"method", c"path", c"handler"],
            routes,
            |row| [row.method.cell(), row.path.cell(), row.handler.cell()],
        );
        report.section(c"hotspots", [c"qn", c"fan_in"], hotspots, |row| {
            [row.qualified_name.cell(), Cell::Int(row.fan_in)]
        });
        report.section(
            c"boundaries",
            [c"from", c"to", c"calls"],
            boundaries,
            |row| [row.from.cell(), row.to.cell(), Cell::Int(row.calls)],
        );
        report.section(
            c"layers",
            [c"name", c"layer", c"reason"],
            layers,
            |row| [row.name.cell(), row.layer.cell(), row.reason.cell()],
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
                // SAFETY: C allocated the name lists with the cluster.
                let [top_nodes, packages, edge_types] = unsafe {
                    [
                        view(row.top_nodes, row.top_node_count),
                        view(row.packages, row.package_count),
                        view(row.edge_types, row.edge_type_count),
                    ]
                }
                .map(|names| Cell::List(names.iter().map(Text::get).collect()));
                [
                    Cell::Int(row.id),
                    row.label.cell(),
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
            |row| [row.path.cell(), row.kind.cell(), Cell::Int(row.children)],
        );
    }
}

impl Drop for Architecture {
    fn drop(&mut self) {
        // SAFETY: C filled the struct and owns its allocations.
        unsafe { cbm_store_architecture_free(&mut self.0) };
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
            cbm_store_count_nodes_scoped(store.as_ptr(), project, path),
            cbm_store_count_edges_scoped(store.as_ptr(), project, path),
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
        cbm_store_normalize_arch_path(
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
            cbm_store_fetch_call_edges(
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
        // SAFETY: C allocated count IDs, and Drop frees them.
        unsafe { view(self.sources, self.count) }
    }

    pub(super) fn targets(&self) -> &[i64] {
        // SAFETY: C allocated count IDs, and Drop frees them.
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
        // SAFETY: C allocated both arrays, or they are NULL.
        unsafe { cbm_store_free_call_edges(self.sources, self.targets) };
    }
}

/// The qualified name of a node, or `#ID` for a node that is gone.
pub(super) fn qualified_name(store: &Store<'_>, id: i64) -> CString {
    let mut node = Node::default();
    // SAFETY: C fills the node with owned strings or leaves it empty, and the
    // free function accepts both. The name is copied before that.
    let name = unsafe {
        ffi_output::written(&node, 1);
        let status =
            cbm_store_find_node_by_id(store.as_ptr().cast(), id, &mut node);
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
    fn cbm_store_get_schema(
        store: *mut c_void,
        project: *const c_char,
        out: *mut SchemaInfo,
    ) -> c_int;
    fn cbm_store_get_schema_counts_scoped(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        out: *mut SchemaInfo,
    ) -> c_int;
    fn cbm_store_schema_free(info: *mut SchemaInfo);
    fn cbm_store_get_architecture(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        aspects: *const *const c_char,
        aspect_count: c_int,
        out: *mut ArchitectureInfo,
    ) -> c_int;
    fn cbm_store_architecture_free(info: *mut ArchitectureInfo);
    fn cbm_store_count_nodes_scoped(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
    ) -> c_int;
    fn cbm_store_count_edges_scoped(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
    ) -> c_int;
    fn cbm_store_normalize_arch_path(
        path: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_store_fetch_call_edges(
        store: *mut c_void,
        project: *const c_char,
        max_edges: c_int,
        sources: *mut *mut i64,
        targets: *mut *mut i64,
        count: *mut c_int,
        truncated: *mut bool,
    ) -> c_int;
    fn cbm_store_free_call_edges(sources: *mut i64, targets: *mut i64);
    fn cbm_store_find_node_by_id(
        store: *mut mcp_impact_graph::Store,
        id: i64,
        out: *mut Node,
    ) -> c_int;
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
