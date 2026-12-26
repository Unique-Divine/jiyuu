//! The rows that the C store returns for one request.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ops::Deref;
use std::{ptr, slice};

use crate::ffi_output::{self, c_str};
use crate::request::optional;
use crate::snippet_window::response::native::{CoverageRow, Node};

const OK: c_int = 0;

/// A row type with the C function that frees an array of it.
pub(crate) trait Row: Sized {
    const FREE: unsafe extern "C" fn(*mut Self, c_int);
}

/// An array that a store query allocated.
pub(crate) struct Rows<T: Row> {
    data: *mut T,
    count: c_int,
    /// Whether the query succeeded. A failed one can leave some rows.
    pub(crate) complete: bool,
}

impl<T: Row> Rows<T> {
    fn read(query: impl FnOnce(*mut *mut T, *mut c_int) -> c_int) -> Self {
        let (mut data, mut count) = (ptr::null_mut(), 0);
        ffi_output::rows(slice::from_ref(&data));
        ffi_output::rows(slice::from_ref(&count));
        let complete = query(&mut data, &mut count) == OK;
        Self {
            data,
            count,
            complete,
        }
    }
}

impl<T: Row> Deref for Rows<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match usize::try_from(self.count) {
            // SAFETY: The query returned this many initialized rows.
            Ok(count) if count > 0 && !self.data.is_null() => unsafe {
                slice::from_raw_parts(self.data, count)
            },
            _ => &[],
        }
    }
}

impl<T: Row> Drop for Rows<T> {
    fn drop(&mut self) {
        // SAFETY: This guard owns the array, and C accepts NULL.
        unsafe { T::FREE(self.data, self.count) };
    }
}

impl Row for Node {
    const FREE: unsafe extern "C" fn(*mut Self, c_int) = cbm_store_free_nodes;
}

impl Row for Edge {
    const FREE: unsafe extern "C" fn(*mut Self, c_int) = cbm_store_free_edges;
}

impl Row for CoverageRow {
    const FREE: unsafe extern "C" fn(*mut Self, c_int) = cbm_store_free_coverage;
}

impl Row for DocCandidate {
    const FREE: unsafe extern "C" fn(*mut Self, c_int) =
        cbm_store_doc_candidates_free;
}

/// Mirrors cbm_edge_t.
#[repr(C)]
pub(crate) struct Edge {
    id: i64,
    project: *const c_char,
    pub(super) source_id: i64,
    target_id: i64,
    kind: *const c_char,
    properties: *const c_char,
}

/// Mirrors cbm_doc_candidate_t.
#[repr(C)]
pub(crate) struct DocCandidate {
    section_qn: *const c_char,
    target_qn: *const c_char,
    rank: c_int,
    score: f64,
    pub(crate) probability: f64,
    evidence: *const c_char,
}

/// Mirrors cbm_node_hop_t.
#[repr(C)]
pub(super) struct NodeHop {
    pub(super) node: Node,
    pub(super) hop: c_int,
}

/// Mirrors cbm_edge_info_t.
#[repr(C)]
pub(super) struct EdgeInfo {
    from_name: *const c_char,
    to_name: *const c_char,
    kind: *const c_char,
    confidence: f64,
    pub(super) source_id: i64,
    pub(super) target_id: i64,
    properties: *const c_char,
}

/// Mirrors cbm_traverse_result_t.
#[repr(C)]
struct TraverseResult {
    root: Node,
    visited: *mut NodeHop,
    visited_count: c_int,
    edges: *mut EdgeInfo,
    edge_count: c_int,
    truncated: bool,
    edges_truncated: bool,
}

/// Mirrors cbm_coverage_meta_t.
#[repr(C)]
struct CoverageMeta {
    project: *const c_char,
    generation: *const c_char,
    index_mode: *const c_char,
    recorded_at: *const c_char,
    recording_status: *const c_char,
    ignored_files_stored: c_int,
    ignored_files_total: c_int,
    coverage_version: c_int,
    hash_records_complete: bool,
    unresolved_calls_complete: bool,
    indexed_checkout_sha: *const c_char,
}

// Keep in sync with the assertions in tests/test_mcp.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<CoverageRow>() == 24);
    assert!(size_of::<Edge>() == 48);
    assert!(offset_of!(Edge, source_id) == 16);
    assert!(offset_of!(Edge, properties) == 40);
    assert!(size_of::<DocCandidate>() == 48);
    assert!(offset_of!(DocCandidate, probability) == 32);
    assert!(offset_of!(DocCandidate, evidence) == 40);
    assert!(size_of::<NodeHop>() == 72);
    assert!(offset_of!(NodeHop, hop) == 64);
    assert!(size_of::<EdgeInfo>() == 56);
    assert!(offset_of!(EdgeInfo, kind) == 16);
    assert!(offset_of!(EdgeInfo, source_id) == 32);
    assert!(offset_of!(EdgeInfo, properties) == 48);
    assert!(size_of::<TraverseResult>() == 96);
    assert!(offset_of!(TraverseResult, visited) == 64);
    assert!(offset_of!(TraverseResult, edges) == 80);
    assert!(offset_of!(TraverseResult, truncated) == 92);
    assert!(offset_of!(TraverseResult, edges_truncated) == 93);
    assert!(size_of::<CoverageMeta>() == 64);
    assert!(offset_of!(CoverageMeta, coverage_version) == 48);
    assert!(offset_of!(CoverageMeta, unresolved_calls_complete) == 53);
};

/// The strings of a row live as long as the row. A NULL column reads as "".
macro_rules! texts {
    ($row:ty { $($method:ident: $field:ident),* $(,)? }) => {
        impl $row {
            $(pub(crate) fn $method(&self) -> &CStr {
                // SAFETY: C allocated the string with the borrowed row.
                unsafe { optional(self.$field) }.unwrap_or(c"")
            })*
        }
    };
}

texts!(Node {
    project_name: project,
    label_text: label,
    short_name: name,
    qn: qualified_name,
    path: file_path,
    properties: properties_json,
});
texts!(Edge {
    properties: properties
});
texts!(EdgeInfo {
    kind: kind,
    properties: properties
});
texts!(CoverageRow {
    file: path,
    detail_text: detail
});
texts!(DocCandidate {
    section: section_qn,
    target: target_qn,
    evidence: evidence,
});

impl Node {
    pub(crate) fn is_callable(&self) -> bool {
        matches!(self.label_text().to_bytes(), b"Function" | b"Method")
    }
}

/// One node that a store query copied out.
pub(crate) struct OwnedNode(Node);

impl OwnedNode {
    fn read(query: impl FnOnce(*mut Node) -> c_int) -> Option<Self> {
        // SAFETY: Zero is a valid empty value of every field.
        let mut node = Self(unsafe { std::mem::zeroed() });
        ffi_output::rows(slice::from_ref(&node.0));
        (query(&mut node.0) == OK).then_some(node)
    }
}

impl Deref for OwnedNode {
    type Target = Node;

    fn deref(&self) -> &Node {
        &self.0
    }
}

impl Drop for OwnedNode {
    fn drop(&mut self) {
        // SAFETY: C allocated the fields, or left them NULL.
        unsafe { cbm_node_free_fields(&mut self.0) };
    }
}

/// A live graph database. C reports an error for a NULL handle.
#[derive(Clone, Copy)]
pub(crate) struct Graph<'a> {
    store: *mut c_void,
    pub(crate) project: &'a CStr,
}

// SAFETY, for every call below: the store lives for the request, the strings
// are terminated, and C copies what it keeps.
impl<'a> Graph<'a> {
    /// # Safety
    /// `store` is NULL or stays open while the graph is in use.
    pub(crate) unsafe fn new(store: *mut c_void, project: &'a CStr) -> Self {
        Self { store, project }
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.store
    }

    /// The publication the store holds, or "" when it cannot be read.
    pub(crate) fn generation(&self) -> CString {
        let mut text = [0_u8; 96];
        ffi_output::bytes(&text);
        unsafe {
            cbm_store_generation(
                self.store,
                text.as_mut_ptr().cast(),
                text.len(),
            );
        }
        CStr::from_bytes_until_nul(&text)
            .unwrap_or_default()
            .to_owned()
    }

    pub(crate) fn node_by_qn(&self, qn: &CStr) -> Option<OwnedNode> {
        OwnedNode::read(|out| unsafe {
            cbm_store_find_node_by_qn(
                self.store,
                c_str(self.project),
                c_str(qn),
                out,
            )
        })
    }

    pub(super) fn node_by_id(&self, id: i64) -> Option<OwnedNode> {
        OwnedNode::read(|out| unsafe {
            cbm_store_find_node_by_id(self.store, id, out)
        })
    }

    pub(super) fn nodes_by_name(&self, name: &CStr) -> Rows<Node> {
        Rows::read(|out, count| unsafe {
            cbm_store_find_nodes_by_name(
                self.store,
                c_str(self.project),
                c_str(name),
                out,
                count,
            )
        })
    }

    /// The overloads of a qualified name without its signature.
    pub(crate) fn nodes_by_qn_base(
        &self,
        base: &CStr,
        suffix: bool,
    ) -> Rows<Node> {
        Rows::read(|out, count| unsafe {
            cbm_store_find_nodes_by_qn_base(
                self.store,
                c_str(self.project),
                c_str(base),
                suffix,
                out,
                count,
            )
        })
    }

    pub(crate) fn nodes_by_qn_suffix(&self, suffix: &CStr) -> Rows<Node> {
        Rows::read(|out, count| unsafe {
            cbm_store_find_nodes_by_qn_suffix(
                self.store,
                c_str(self.project),
                c_str(suffix),
                out,
                count,
            )
        })
    }

    pub(crate) fn nodes_by_file(&self, path: &CStr) -> Rows<Node> {
        Rows::read(|out, count| unsafe {
            cbm_store_find_nodes_by_file(
                self.store,
                c_str(self.project),
                c_str(path),
                out,
                count,
            )
        })
    }

    pub(super) fn edges_to(&self, target: i64, kind: &CStr) -> Rows<Edge> {
        Rows::read(|out, count| unsafe {
            cbm_store_find_edges_by_target_type(
                self.store,
                target,
                c_str(kind),
                out,
                count,
            )
        })
    }

    pub(crate) fn coverage(&self, path: &CStr) -> Rows<CoverageRow> {
        Rows::read(|out, count| unsafe {
            cbm_store_coverage_get_path(
                self.store,
                c_str(self.project),
                c_str(path),
                out,
                count,
            )
        })
    }

    pub(super) fn unresolved_calls(&self, path: &CStr) -> Rows<CoverageRow> {
        Rows::read(|out, count| unsafe {
            cbm_store_coverage_get_unresolved_path(
                self.store,
                c_str(self.project),
                c_str(path),
                out,
                count,
            )
        })
    }

    /// Whether an unresolved call can target `qn`. `None` when unreadable.
    pub(super) fn is_unresolved_candidate(&self, qn: &CStr) -> Option<bool> {
        let mut found = false;
        let code = unsafe {
            cbm_store_coverage_has_unresolved_candidate(
                self.store,
                c_str(self.project),
                c_str(qn),
                &mut found,
            )
        };
        (code == OK).then_some(found)
    }

    /// Whether the index recorded every call it could not resolve.
    pub(super) fn records_unresolved_calls(&self) -> bool {
        const FIRST_VERSION: c_int = 5; // CBM_UNRESOLVED_CALL_COVERAGE_VERSION
        // SAFETY: Zero is a valid empty value of every field, and C frees the
        // strings it wrote.
        unsafe {
            let mut meta: CoverageMeta = std::mem::zeroed();
            ffi_output::written(&meta, 1);
            let code = cbm_store_coverage_meta_get(
                self.store,
                c_str(self.project),
                &mut meta,
            );
            let available = code == OK
                && meta.coverage_version >= FIRST_VERSION
                && meta.unresolved_calls_complete;
            cbm_store_coverage_meta_clear(&mut meta);
            available
        }
    }

    /// The candidates of one section, or the sections of one target.
    pub(crate) fn doc_candidates(
        &self,
        qn: &CStr,
        by_section: bool,
        limit: c_int,
    ) -> Rows<DocCandidate> {
        let qn = c_str(qn);
        let (section, target) = if by_section {
            (qn, ptr::null())
        } else {
            (ptr::null(), qn)
        };
        Rows::read(|out, count| unsafe {
            cbm_store_doc_candidates_get(
                self.store,
                c_str(self.project),
                section,
                target,
                limit,
                out,
                count,
            )
        })
    }

    pub(crate) fn path_candidates(
        &self,
        path: &CStr,
        limit: c_int,
    ) -> Rows<DocCandidate> {
        Rows::read(|out, count| unsafe {
            cbm_store_doc_candidates_for_path(
                self.store,
                c_str(self.project),
                c_str(path),
                limit,
                out,
                count,
            )
        })
    }

    /// Everything within `depth` hops of `start`. `None` on a store error.
    pub(super) fn walk(&self, start: i64, walk: &Walk<'_>) -> Option<Visited> {
        // SAFETY: Zero is a valid empty value of every field.
        let mut visited = Visited(unsafe { std::mem::zeroed() });
        ffi_output::rows(slice::from_ref(&visited.0));
        let kinds: Vec<_> = walk.kinds.iter().map(|kind| c_str(kind)).collect();
        let (kinds, kind_count) = crate::request::lend(&kinds);
        let code = unsafe {
            cbm_store_bfs_with_edge_limit(
                self.store,
                start,
                c_str(walk.direction),
                kinds,
                kind_count,
                walk.depth,
                super::MAX_ROWS,
                walk.edge_limit,
                &mut visited.0,
            )
        };
        (code == OK).then_some(visited)
    }
}

pub(super) struct Walk<'a> {
    pub(super) direction: &'a CStr,
    pub(super) kinds: &'a [&'a CStr],
    pub(super) depth: c_int,
    pub(super) edge_limit: c_int,
}

/// The nodes and edges one walk reached.
pub(super) struct Visited(TraverseResult);

impl Visited {
    pub(super) fn nodes(&self) -> &[NodeHop] {
        match usize::try_from(self.0.visited_count) {
            // SAFETY: C allocated the rows, and Drop frees them.
            Ok(count) if count > 0 => unsafe {
                slice::from_raw_parts(self.0.visited, count)
            },
            _ => &[],
        }
    }

    pub(super) fn edges(&self) -> &[EdgeInfo] {
        match usize::try_from(self.0.edge_count) {
            // SAFETY: C allocated the rows, and Drop frees them.
            Ok(count) if count > 0 => unsafe {
                slice::from_raw_parts(self.0.edges, count)
            },
            _ => &[],
        }
    }

    pub(super) fn truncated(&self) -> bool {
        self.0.truncated
    }

    pub(super) fn edges_truncated(&self) -> bool {
        self.0.edges_truncated
    }
}

impl Drop for Visited {
    fn drop(&mut self) {
        // SAFETY: C filled the struct and owns its allocations.
        unsafe { cbm_store_traverse_free(&mut self.0) };
    }
}

/// Order for `qsort` in detect_changes: qualified name, then distance.
///
/// # Safety
/// Both pointers must be live cbm_node_hop_t rows.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_tree_hop_cmp_qn(
    a: *const c_void,
    b: *const c_void,
) -> c_int {
    // SAFETY: The caller supplies the live rows.
    let (a, b) = unsafe { (&*a.cast::<NodeHop>(), &*b.cast::<NodeHop>()) };
    a.node.qn().cmp(b.node.qn()).then(a.hop.cmp(&b.hop)) as c_int
}

// Other modules declare some of these with their own names for the same C
// types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_free_nodes(nodes: *mut Node, count: c_int);
    fn cbm_store_free_edges(edges: *mut Edge, count: c_int);
    fn cbm_store_free_coverage(rows: *mut CoverageRow, count: c_int);
    fn cbm_store_doc_candidates_free(rows: *mut DocCandidate, count: c_int);
    fn cbm_node_free_fields(node: *mut Node);
    fn cbm_store_generation(
        store: *mut c_void,
        text: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_store_find_node_by_qn(
        store: *mut c_void,
        project: *const c_char,
        qn: *const c_char,
        out: *mut Node,
    ) -> c_int;
    fn cbm_store_find_node_by_id(
        store: *mut c_void,
        id: i64,
        out: *mut Node,
    ) -> c_int;
    fn cbm_store_find_nodes_by_name(
        store: *mut c_void,
        project: *const c_char,
        name: *const c_char,
        out: *mut *mut Node,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_find_nodes_by_qn_base(
        store: *mut c_void,
        project: *const c_char,
        base: *const c_char,
        suffix: bool,
        out: *mut *mut Node,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_find_nodes_by_qn_suffix(
        store: *mut c_void,
        project: *const c_char,
        suffix: *const c_char,
        out: *mut *mut Node,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_find_nodes_by_file(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        out: *mut *mut Node,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_find_edges_by_target_type(
        store: *mut c_void,
        target: i64,
        kind: *const c_char,
        out: *mut *mut Edge,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_coverage_get_path(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        out: *mut *mut CoverageRow,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_coverage_get_unresolved_path(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        out: *mut *mut CoverageRow,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_coverage_has_unresolved_candidate(
        store: *mut c_void,
        project: *const c_char,
        candidate: *const c_char,
        found: *mut bool,
    ) -> c_int;
    fn cbm_store_coverage_meta_get(
        store: *mut c_void,
        project: *const c_char,
        out: *mut CoverageMeta,
    ) -> c_int;
    fn cbm_store_coverage_meta_clear(meta: *mut CoverageMeta);
    fn cbm_store_doc_candidates_get(
        store: *mut c_void,
        project: *const c_char,
        section: *const c_char,
        target: *const c_char,
        limit: c_int,
        out: *mut *mut DocCandidate,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_doc_candidates_for_path(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        limit: c_int,
        out: *mut *mut DocCandidate,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_bfs_with_edge_limit(
        store: *mut c_void,
        start: i64,
        direction: *const c_char,
        kinds: *const *const c_char,
        kind_count: c_int,
        depth: c_int,
        limit: c_int,
        edge_limit: c_int,
        out: *mut TraverseResult,
    ) -> c_int;
    fn cbm_store_traverse_free(result: *mut TraverseResult);
}
