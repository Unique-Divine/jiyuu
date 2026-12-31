//! C entry points of [`crate::delta_derived`].

use crate::delta_derived as derived;
use crate::delta_patch::{Edge, Node};
use crate::delta_patch_ffi::{edge_view, node_view};
use crate::delta_rows_ffi::{FAILED, Store, bytes, connection};
use crate::native_graph_buffer::{
    cbm_gbuf_find_by_label, cbm_gbuf_find_edges_by_type,
};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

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
