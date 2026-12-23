//! Links between a document section and code, with a judged probability.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use super::response::native::{Candidate, CandidateSink, Node};
use crate::ffi_output::c_str;
use crate::request::{Arguments, integer};
use crate::trace_tools::graph::{DocCandidate, Graph};

const MAX_SECTIONS: c_int = 5;
const MAX_TARGETS: c_int = 10;

/// Emit each row whose other end still exists: an incremental index can have
/// renamed or removed it.
///
/// # Safety
/// `emit` must accept `context`.
unsafe fn visit(
    graph: Graph<'_>,
    rows: &[DocCandidate],
    by_section: bool,
    emit: CandidateSink,
    context: *mut c_void,
) {
    for row in rows {
        let other = if by_section {
            row.target()
        } else {
            row.section()
        };
        let Some(node) = graph.node_by_qn(other) else {
            continue;
        };
        let evidence = Arguments::parse(row.evidence()).unwrap_or_default();
        let [kind, position] =
            ["kind", "position"].map(|key| evidence.string(key));
        let [shared_terms, name_tokens] = ["shared_terms", "name_tokens"]
            .map(|key| evidence.get(key).and_then(integer));
        let text = |text: &Option<_>| text.as_deref().map_or(ptr::null(), c_str);
        let candidate = Candidate {
            node: &*node,
            probability: row.probability,
            kind: text(&kind),
            position: text(&position),
            shared_terms: shared_terms.unwrap_or(0) as c_int,
            name_tokens: name_tokens.unwrap_or(0) as c_int,
            has_shared_terms: shared_terms.is_some(),
            has_name_tokens: name_tokens.is_some(),
        };
        crate::ffi_output::rows(std::slice::from_ref(&candidate));
        // SAFETY: The caller pairs the sink with its context, and the row
        // outlives the call.
        unsafe { emit(context, &candidate) };
    }
}

/// Visit the targets of a section, or the sections about another node.
///
/// # Safety
/// The store and the node must be live, and `emit` must accept `context`.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_mcp_snippet_visit_candidates(
    store: *mut c_void,
    node: *const Node,
    by_section: bool,
    emit: CandidateSink,
    context: *mut c_void,
) {
    let limit = if by_section {
        MAX_TARGETS
    } else {
        MAX_SECTIONS
    };
    // SAFETY: The caller lends all three for this call.
    unsafe {
        let node = &*node;
        let graph = Graph::new(store, node.project_name());
        let rows = graph.doc_candidates(node.qn(), by_section, limit);
        if rows.complete {
            visit(graph, &rows, by_section, emit, context);
        }
    }
}

/// Visit the sections about a file or about a folder that holds it.
///
/// # Safety
/// The store must be live, the strings terminated, and `emit` must accept
/// `context`.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_visit_path_candidates(
    store: *mut c_void,
    project: *const c_char,
    path: *const c_char,
    emit: CandidateSink,
    context: *mut c_void,
) {
    // SAFETY: The caller lends all of them for this call.
    unsafe {
        let graph = Graph::new(store, CStr::from_ptr(project));
        let rows = graph.path_candidates(CStr::from_ptr(path), MAX_SECTIONS);
        if rows.complete {
            visit(graph, &rows, false, emit, context);
        }
    }
}
