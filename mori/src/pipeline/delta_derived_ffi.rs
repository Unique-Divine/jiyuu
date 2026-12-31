//! C entry points of [`crate::delta_derived`].

use crate::delta_derived::{self as derived, Branch, Candidate, Token};
use crate::delta_patch::{Edge, Node};
use crate::delta_patch_ffi::{
    cbm_gbuf_foreach_edge, cbm_gbuf_foreach_node, edge_view, node_view, optional,
};
use crate::delta_rows_ffi::{FAILED, Store, bytes, connection, list};
use crate::graph_buffer::{DumpTokenVector, DumpVector};
use crate::native_graph_buffer::{
    Edge as CEdge, Node as CNode, cbm_gbuf_find_by_label,
    cbm_gbuf_find_edges_by_type,
};
use crate::store_doc_candidates_ffi::Row as DocCandidate;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

unsafe extern "C" {
    fn cbm_gbuf_vectors(
        graph: *const c_void,
        count: *mut c_int,
    ) -> *const DumpVector;
    fn cbm_gbuf_token_vectors(
        graph: *const c_void,
        count: *mut c_int,
    ) -> *const DumpTokenVector;
}

/// # Safety
/// `rows` is null, or points to `count` rows that outlive the result.
unsafe fn rows<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
    let count = usize::try_from(count).unwrap_or(0);
    if rows.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the caller upholds it.
    unsafe { slice::from_raw_parts(rows, count) }
}

/// # Safety
/// `node` is live, and `data` is a `Vec<(i64, &[u8])>` that nothing else
/// borrows and that does not outlive the node.
unsafe extern "C" fn collect_properties(node: *const CNode, data: *mut c_void) {
    // SAFETY: the caller upholds it.
    unsafe {
        let nodes = &mut *data.cast::<Vec<(i64, &[u8])>>();
        if let Some(properties) = optional((*node).properties_json) {
            nodes.push(((*node).id, properties));
        }
    }
}

/// The id and the properties of every node that has properties.
///
/// # Safety
/// `graph` is live, and does not change while the result is in use.
unsafe fn node_properties<'a>(graph: *const c_void) -> Vec<(i64, &'a [u8])> {
    let mut nodes: Vec<(i64, &[u8])> = Vec::new();
    // SAFETY: the caller upholds it. The visitor runs only inside this call.
    unsafe {
        cbm_gbuf_foreach_node(
            graph,
            Some(collect_properties),
            (&raw mut nodes).cast(),
        );
    }
    nodes
}

/// # Safety
/// `edge` is live, and `data` is a `Vec<Edge>` that nothing else borrows and
/// that does not outlive the edge.
unsafe extern "C" fn collect_edge(edge: *const CEdge, data: *mut c_void) {
    // SAFETY: the caller upholds it.
    unsafe {
        (*data.cast::<Vec<Edge<'_>>>()).push(edge_view(&*edge));
    }
}

/// # Safety
/// `graph` is live, and does not change while the result is in use.
unsafe fn nodes_labelled<'a>(
    graph: *const c_void,
    label: &CStr,
) -> impl Iterator<Item = Node<'a>> {
    let (mut rows, mut count) = (null(), 0);
    // SAFETY: the caller upholds it. The buffer sets the list and its length.
    unsafe {
        cbm_gbuf_find_by_label(graph, label.as_ptr(), &mut rows, &mut count);
        (0..usize::try_from(count).unwrap_or(0))
            .map(move |i| node_view(&**rows.add(i)))
    }
}

/// The edges of each kind, one kind after the other.
///
/// # Safety
/// `graph` is live, and does not change while the result is in use.
unsafe fn edges_of<'a>(
    graph: *const c_void,
    kinds: &'a [&'a CStr],
) -> impl Iterator<Item = Edge<'a>> {
    kinds.iter().flat_map(move |kind| {
        let (mut rows, mut count) = (null(), 0);
        // SAFETY: the caller upholds it. The buffer sets the list and its
        // length.
        unsafe {
            cbm_gbuf_find_edges_by_type(
                graph,
                kind.as_ptr(),
                &mut rows,
                &mut count,
            );
            (0..usize::try_from(count).unwrap_or(0))
                .map(move |i| edge_view(&**rows.add(i)))
        }
    })
}

/// Store what the route pass made: Routes with a new id, and their edges.
/// Returns 0, or -1 with the database unchanged.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_write_routes(
    store: Store,
    project: *const c_char,
    graph: *const c_void,
    first_new_id: i64,
) -> c_int {
    const KINDS: &[&CStr] = &[
        c"HTTP_CALLS",
        c"ASYNC_CALLS",
        c"HANDLES",
        c"INFRA_MAPS",
        c"DATA_FLOWS",
    ];
    // SAFETY: C lends the store, the project and the graph for this call, and
    // nothing changes the graph meanwhile.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        let routes = nodes_labelled(graph, c"Route");
        let edges = edges_of(graph, KINDS);
        derived::write_routes(&db, bytes(project), first_new_id, routes, edges)
            .map_or(FAILED, |()| 0)
    }
}

/// Replace what the similarity and semantic passes store, as a whole. Returns
/// 0, or -1 with the database unchanged.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_write_related(
    store: Store,
    project: *const c_char,
    graph: *const c_void,
) -> c_int {
    const KINDS: &[&CStr] =
        &[c"SIMILAR_TO", c"SEMANTICALLY_RELATED", c"OVERRIDE"];
    // SAFETY: C lends the store, the project and the graph for this call, and
    // nothing changes the graph meanwhile. The buffer owns every vector with
    // its length.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        let mut count = 0;
        let vectors = cbm_gbuf_vectors(graph, &mut count);
        let vectors = rows(vectors, count);
        let tokens = cbm_gbuf_token_vectors(graph, &mut count);
        let tokens = rows(tokens, count);
        derived::write_related(
            &db,
            bytes(project),
            edges_of(graph, KINDS),
            node_properties(graph),
            vectors
                .iter()
                .map(|v| (v.node_id, rows(v.vector, v.vector_len))),
            tokens.iter().map(|t| Token {
                id: t.id,
                text: bytes(t.token),
                vector: rows(t.vector, t.vector_len),
                idf: t.idf,
            }),
        )
        .map_or(FAILED, |()| 0)
    }
}

/// Replace the document candidates of the sections in `paths`, and drop those
/// of sections that are gone. Returns 0, or -1 with the database unchanged.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_merge_doc_candidates(
    store: Store,
    project: *const c_char,
    paths: *const *const c_char,
    path_count: c_int,
    candidates: *const DocCandidate,
    candidate_count: c_int,
) -> c_int {
    // SAFETY: C lends the store, the project, the paths and the rows for this
    // call.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        let paths = list(paths, usize::try_from(path_count).unwrap_or(0));
        // A row without a section or a target is skipped.
        let candidates = rows(candidates, candidate_count)
            .iter()
            .filter(|c| !c.section.is_null() && !c.target.is_null())
            .map(|c| Candidate {
                section: bytes(c.section),
                target: bytes(c.target),
                rank: c.rank,
                score: c.score,
                p: c.p,
                evidence: bytes(c.evidence),
            });
        derived::merge_doc_candidates(&db, bytes(project), &paths, candidates)
            .map_or(FAILED, |()| 0)
    }
}

/// Write the Git layer: the File properties and `FILE_CHANGES_WITH` edges of
/// `files`, and the Branch node with its edges. Returns 0, or -1 with the
/// database unchanged.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_write_git(
    store: Store,
    project: *const c_char,
    files: *const c_void,
    branch_name: *const c_char,
    branch_qn: *const c_char,
    branch_props: *const c_char,
) -> c_int {
    // SAFETY: C lends the store, the strings and the graph for this call, and
    // nothing changes the graph meanwhile.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        let branch = Branch {
            name: optional(branch_name),
            qualified_name: optional(branch_qn),
            properties: optional(branch_props),
        };
        let mut edges: Vec<Edge<'_>> = Vec::new();
        cbm_gbuf_foreach_edge(
            files,
            Some(collect_edge),
            (&raw mut edges).cast(),
        );
        let files = node_properties(files);
        derived::write_git(&db, bytes(project), &branch, files, edges)
            .map_or(FAILED, |()| 0)
    }
}
