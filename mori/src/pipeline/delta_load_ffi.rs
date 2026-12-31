//! C entry points of [`crate::delta_load`]. Failures are -1, as in C.

use crate::delta_load as load;
use crate::delta_proxy_ffi::{put, text};
use crate::delta_rows_ffi::{FAILED, Store, bytes, connection};
use crate::native_graph_buffer::cbm_gbuf_insert_edge;
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::null;

/// Load every File node into `files` under its stored id. Returns 0 or -1.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_load_files(
    store: Store,
    project: *const c_char,
    files: *mut c_void,
) -> c_int {
    // SAFETY: C lends the store, the project and the graph for this call.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        load::files(&db, bytes(project), |node| put(files, node))
            .map_or(FAILED, |()| 0)
    }
}

/// Load the staged graph into `graph` for the route, similarity and semantic
/// passes, under the stored ids. Returns 0 or -1.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_load_related(
    store: Store,
    project: *const c_char,
    graph: *mut c_void,
) -> c_int {
    // SAFETY: C lends the store, the project and the graph for this call. The
    // buffer copies the strings.
    unsafe {
        let Some(db) = connection(store) else {
            return FAILED;
        };
        load::related(
            &db,
            bytes(project),
            |node| put(graph, node),
            |edge| {
                let [kind, properties] =
                    [edge.kind, edge.properties].map(|value| value.map(text));
                let raw = |value: &Option<CString>| {
                    value.as_ref().map_or(null(), |value| value.as_ptr())
                };
                cbm_gbuf_insert_edge(
                    graph,
                    edge.ends.0,
                    edge.ends.1,
                    raw(&kind),
                    raw(&properties),
                );
            },
        )
        .map_or(FAILED, |()| 0)
    }
}

/// 1 if the file holds a node that the semantic passes weigh words from, 0 if
/// not, -1 on an error. `*stored` tells whether the index has the file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_delta_file_defines(
    store: Store,
    project: *const c_char,
    path: *const c_char,
    stored: *mut bool,
) -> c_int {
    // SAFETY: C lends the store and the strings, and `stored` is writable.
    unsafe {
        let state = connection(store).and_then(|db| {
            load::file_state(&db, bytes(project), bytes(path)).ok()
        });
        let Some(state) = state else {
            return FAILED;
        };
        stored.write(state.stored);
        c_int::from(state.defines)
    }
}
