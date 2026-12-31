//! The C entry point of [`crate::delta_patch`].

use crate::delta_patch::{Edge, Failure, Node, Patch, Saved, Written};
use crate::delta_proxy_ffi::{ERROR, INFO, log, text};
use crate::delta_rows_ffi::{CSavedEdge, FAILED, Store, bytes, connection};
use crate::native_graph_buffer::{Edge as CEdge, Node as CNode};
use std::ffi::{c_char, c_int, c_void};

pub(crate) type Visit<T> = unsafe extern "C" fn(*const T, *mut c_void);

unsafe extern "C" {
    fn cbm_gbuf_settle_variants(graph: *mut c_void);
    pub(crate) fn cbm_gbuf_foreach_node(
        graph: *const c_void,
        visit: Option<Visit<CNode>>,
        data: *mut c_void,
    );
    pub(crate) fn cbm_gbuf_foreach_edge(
        graph: *const c_void,
        visit: Option<Visit<CEdge>>,
        data: *mut c_void,
    );
}

/// The open patch, and the first failure. The buffer cannot stop a visit, so
/// the visitors do nothing after a failure.
struct Visitor<'db> {
    patch: Patch<'db>,
    result: Result<(), Failure>,
}

/// # Safety
/// `raw` is null or a terminated string that outlives the result.
pub(crate) unsafe fn optional<'a>(raw: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: the caller upholds it.
    (!raw.is_null()).then(|| unsafe { bytes(raw) })
}

/// # Safety
/// The row's strings are null or terminated, and outlive the result.
pub(crate) unsafe fn node_view(node: &CNode) -> Node<'_> {
    // SAFETY: the caller upholds it.
    unsafe {
        Node {
            id: node.id,
            label: optional(node.label),
            name: optional(node.name),
            qualified_name: optional(node.qualified_name),
            file: optional(node.file_path),
            lines: (node.start_line, node.end_line),
            properties: optional(node.properties_json),
        }
    }
}

/// # Safety
/// The row's strings are null or terminated, and outlive the result.
pub(crate) unsafe fn edge_view(edge: &CEdge) -> Edge<'_> {
    // SAFETY: the caller upholds it.
    unsafe {
        Edge {
            ends: (edge.source_id, edge.target_id),
            kind: optional(edge.kind),
            properties: optional(edge.properties_json),
        }
    }
}

/// # Safety
/// `node` is live, and `data` is a [`Visitor`] that nothing else borrows.
unsafe extern "C" fn visit_node(node: *const CNode, data: *mut c_void) {
    // SAFETY: the caller upholds it, and the row's strings live as long as it.
    unsafe {
        let visitor = &mut *data.cast::<Visitor<'_>>();
        if visitor.result.is_ok() {
            visitor.result = visitor.patch.node(&node_view(&*node));
        }
    }
}

/// # Safety
/// `edge` is live, and `data` is a [`Visitor`] that nothing else borrows.
unsafe extern "C" fn visit_edge(edge: *const CEdge, data: *mut c_void) {
    // SAFETY: the caller upholds it, and the row's strings live as long as it.
    unsafe {
        let visitor = &mut *data.cast::<Visitor<'_>>();
        if visitor.result.is_ok() {
            visitor.result = visitor.patch.edge(&edge_view(&*edge));
        }
    }
}

/// # Safety
/// `graph` is a live graph buffer, and `saved` points to `count` live rows.
unsafe fn write(
    patch: Patch<'_>,
    graph: *mut c_void,
    saved: *const CSavedEdge,
    count: usize,
) -> Result<Written, Failure> {
    let mut visitor = Visitor {
        patch,
        result: Ok(()),
    };
    // SAFETY: the caller upholds it. The visitors run only inside these calls.
    unsafe {
        // The buffer's own dump settles the spans of colliding names first.
        cbm_gbuf_settle_variants(graph);
        let data = (&raw mut visitor).cast();
        cbm_gbuf_foreach_node(graph, Some(visit_node), data);
        cbm_gbuf_foreach_edge(graph, Some(visit_edge), data);
        let Visitor { patch, result } = visitor;
        result?;
        patch.finish((0..count).map(|i| {
            let edge = &*saved.add(i);
            Saved {
                source: bytes(edge.source_qn),
                target: bytes(edge.target_qn),
                kind: bytes(edge.kind),
                properties: bytes(edge.props),
            }
        }))
    }
}

fn report(failure: Failure) {
    match failure {
        Failure::Sql(_) => {}
        Failure::Edge(kind) => {
            log(
                ERROR,
                c"delta.patch_edge_failed",
                &[(c"type", &text(&kind))],
            );
        }
        Failure::Node {
            id,
            qualified_name,
            error,
            owner,
        } => {
            let name = text(&qualified_name);
            let error = text(error.as_bytes());
            log(
                ERROR,
                c"delta.patch_node_failed",
                &[(c"qn", &name), (c"err", &error)],
            );
            let id = text(id.to_string().as_bytes());
            log(ERROR, c"delta.patch_node_id", &[(c"id", &id)]);
            if let Some((label, name)) = owner {
                log(
                    ERROR,
                    c"delta.patch_id_owner",
                    &[(c"label", &text(&label)), (c"qn", &text(&name))],
                );
            }
        }
    }
}

/// Write the nodes above `max_id`, all edges of `graph` and the saved edges in
/// one transaction. Returns 0, or -1 with the database unchanged.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_patch(
    store: Store,
    project: *const c_char,
    graph: *mut c_void,
    max_id: i64,
    saved: *const CSavedEdge,
    saved_count: c_int,
) -> c_int {
    // SAFETY: C lends the store, the project, the graph and the saved edges
    // for this call.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        let Ok(patch) = Patch::begin(&db, bytes(project), max_id) else {
            return FAILED;
        };
        let count = usize::try_from(saved_count).unwrap_or(0);
        match write(patch, graph, saved, count) {
            Ok(written) => {
                let [nodes, edges, remapped] =
                    [written.nodes, written.edges, written.remapped]
                        .map(|n| text(n.to_string().as_bytes()));
                log(
                    INFO,
                    c"delta.patch",
                    &[
                        (c"nodes", &nodes),
                        (c"edges", &edges),
                        (c"remapped", &remapped),
                    ],
                );
                0
            }
            Err(failure) => {
                report(failure);
                FAILED
            }
        }
    }
}
