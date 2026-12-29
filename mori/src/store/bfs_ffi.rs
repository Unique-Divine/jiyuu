//! Borrow the native store and return C-owned traversal arrays.
use super::store_bfs::{Query, Walk};
use super::store_node_reads_ffi::{cbm_node_free_fields, native_node};
use super::store_param::Param;
use super::store_rows::{EdgeInfo, Hop, Node, Text};
use crate::ffi_output::{c_str, write, written};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, CString, c_void},
    ptr, slice,
};
type Handle = *mut c_void;
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct Traversal {
    pub(crate) root: Node,
    pub(crate) visited: *mut Hop,
    pub(crate) n: i32,
    pub(crate) edges: *mut EdgeInfo,
    pub(crate) m: i32,
    pub(crate) truncated: bool,
    pub(crate) edges_truncated: bool,
}
#[repr(C)]
struct Distance {
    id: i64,
    hop: i32,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: Handle) -> *mut sqlite3;
    fn cbm_store_find_node_by_id(store: Handle, id: i64, out: *mut Node) -> i32;
    fn store_set_error(store: Handle, message: Text);
    fn store_set_error_sqlite(store: Handle, message: Text);
    fn store_graph_mem(store: Handle) -> Handle;
    fn cbm_graph_mem_type_mask(
        graph: Handle,
        types: *const Text,
        count: i32,
    ) -> u64;
    fn cbm_graph_mem_bfs(
        graph: Handle,
        start: i64,
        inbound: bool,
        mask: u64,
        depth: i32,
        hops: *mut *mut Distance,
        count: *mut i32,
    ) -> bool;
    fn cbm_graph_mem_hops_free(data: *mut Distance);
    fn cbm_log(level: i32, message: Text, ...);
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_traverse_free(result: *mut Traversal) {
    // SAFETY: The caller returns a traversal once. Each count covers only
    // initialized entries, including partial output on a failed scan.
    unsafe {
        let Some(out) = result.as_mut() else { return };
        cbm_node_free_fields(&mut out.root);
        for i in 0..out.n {
            cbm_node_free_fields(&mut (*out.visited.add(i as usize)).node);
        }
        libc::free(out.visited.cast());
        for i in 0..out.m {
            let e = &*out.edges.add(i as usize);
            for p in [e.from_name, e.to_name, e.kind, e.properties] {
                libc::free(p.cast_mut().cast());
            }
        }
        libc::free(out.edges.cast());
        write(out, Traversal::default());
    }
}

fn publish(w: Walk, out: &mut Traversal) -> Result<(), ()> {
    // SAFETY: The allocations have one slot per row. Counters advance only
    // after publication so the common free path also handles a failed copy.
    unsafe {
        out.visited =
            libc::calloc(w.nodes.len().max(1), size_of::<Hop>()).cast();
        if out.visited.is_null() {
            return Err(());
        }
        for (row, hop) in w.nodes {
            write(
                out.visited.add(out.n as usize),
                Hop {
                    node: native_node(row)?,
                    hop,
                },
            );
            out.n += 1;
        }
        if !w.edges.is_empty() {
            out.edges =
                libc::calloc(w.edges.len(), size_of::<EdgeInfo>()).cast();
            if out.edges.is_null() {
                return Err(());
            }
            for edge in w.edges {
                let mut failed = false;
                let [from_name, to_name, kind, properties] =
                    edge.names.map(|name| {
                        let Some(s) = name else { return ptr::null() };
                        let p = libc::strdup(c_str(&s));
                        failed |= p.is_null();
                        p.cast_const()
                    });
                write(
                    out.edges.add(out.m as usize),
                    EdgeInfo {
                        from_name,
                        to_name,
                        kind,
                        properties,
                        confidence: 1.,
                        source_id: edge.source,
                        target_id: edge.target,
                    },
                );
                out.m += 1;
                if failed {
                    return Err(());
                }
            }
        }
    }
    Ok(())
}

unsafe fn distances(
    graph: Handle,
    q: &Query<'_>,
    types: &[Text],
) -> Result<Vec<(i64, i32)>, ()> {
    let mut data = ptr::null_mut();
    let mut n = 0;
    // SAFETY: The graph and type list are live through both calls. Copy
    // the returned buffer before returning it to its own allocator.
    unsafe {
        let mask =
            cbm_graph_mem_type_mask(graph, types.as_ptr(), types.len() as i32);
        if !cbm_graph_mem_bfs(
            graph, q.root, q.inbound, mask, q.depth, &mut data, &mut n,
        ) {
            return Err(());
        }
        let hops = (0..n)
            .map(|i| {
                let h = &*data.add(i as usize);
                (h.id, h.hop)
            })
            .collect();
        cbm_graph_mem_hops_free(data);
        Ok(hops)
    }
}

struct Request {
    store: Handle,
    root: i64,
    direction: Text,
    types: *const Text,
    count: i32,
    depth: i32,
    limit: i32,
    trail: bool,
    edges: i32,
    out: *mut Traversal,
}
impl Request {
    unsafe fn run(self, seeds: Option<&[i64]>, truncated: *mut bool) -> i32 {
        let Self {
            store,
            root,
            direction,
            types,
            count,
            depth,
            limit,
            trail,
            edges,
            out,
        } = self;
        // SAFETY: The caller grants exclusive output and store access, including
        // its cached graph. Inputs and the borrowed connection cannot escape.
        unsafe {
            if out.is_null() {
                return -1;
            }
            write(out, Traversal::default());
            let out = &mut *out;
            let raw = cbm_store_get_db(store);
            if raw.is_null() || count > 0 && types.is_null() {
                return -1;
            }
            if seeds.is_none() {
                let rc = cbm_store_find_node_by_id(store, root, &mut out.root);
                if rc != 0 {
                    return rc;
                }
            }
            let default = [c_str(c"CALLS")];
            let types = if count <= 0 {
                &default[..]
            } else {
                slice::from_raw_parts(types, count as usize)
            };
            let kinds = types
                .iter()
                .map(|&p| {
                    if p.is_null() {
                        Param::Null
                    } else {
                        Param::Text(CStr::from_ptr(p).to_bytes())
                    }
                })
                .collect();
            let inbound =
                !direction.is_null() && CStr::from_ptr(direction) == c"inbound";
            let limit = if seeds.is_some() { limit } else { limit.max(0) };
            let q = Query {
                root,
                inbound,
                kinds,
                depth,
                limit,
                trail,
            };
            let graph = if trail || seeds.is_some() {
                ptr::null_mut()
            } else {
                store_graph_mem(store)
            };
            let Ok(db) = Connection::from_handle(raw) else {
                return -1;
            };
            let mut w = Walk::default();
            let result = if graph.is_null() {
                q.visit(&db, seeds, &mut w)
            } else {
                let Ok(hops) = distances(graph, &q, types) else {
                    store_set_error(
                        store,
                        c_str(c"bfs: adjacency walk out of memory"),
                    );
                    return -1;
                };
                q.hydrate(&db, &hops, &mut w)
            };
            if let Some(n) = w.trail_limit
                && let Ok(s) = CString::new(n.to_string())
            {
                cbm_log(
                    2,
                    c_str(c"cypher.trail_truncated"),
                    c_str(c"cte_rows"),
                    c_str(&s),
                    c_str(c"result"),
                    c_str(c"partial"),
                    ptr::null::<std::ffi::c_char>(),
                );
            }
            let result = result.and_then(|()| q.edges(&db, edges, &mut w));
            if let Err(e) = result {
                store_set_error_sqlite(store, c_str(e));
            }
            if seeds.is_none() {
                out.truncated = w.truncated;
            } else if !truncated.is_null() {
                write(truncated, w.truncated);
            }
            out.edges_truncated = w.edges_truncated;
            let copied = publish(w, out);
            written(out, 1);
            if copied.is_err() || result.is_err() {
                -1
            } else {
                0
            }
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_bfs(
    store: Handle,
    root: i64,
    direction: Text,
    types: *const Text,
    count: i32,
    depth: i32,
    limit: i32,
    out: *mut Traversal,
) -> i32 {
    // SAFETY: The caller lends its store, input arrays and output slots for this call.
    unsafe {
        Request {
            store,
            root,
            direction,
            types,
            count,
            depth,
            limit,
            trail: false,
            edges: -1,
            out,
        }
        .run(None, ptr::null_mut())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_bfs_trail(
    store: Handle,
    root: i64,
    direction: Text,
    types: *const Text,
    count: i32,
    depth: i32,
    limit: i32,
    out: *mut Traversal,
) -> i32 {
    // SAFETY: The caller lends its store, input arrays and output slots for this call.
    unsafe {
        Request {
            store,
            root,
            direction,
            types,
            count,
            depth,
            limit,
            trail: true,
            edges: -1,
            out,
        }
        .run(None, ptr::null_mut())
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_bfs_with_edge_limit(
    store: Handle,
    root: i64,
    direction: Text,
    types: *const Text,
    count: i32,
    depth: i32,
    limit: i32,
    edges: i32,
    out: *mut Traversal,
) -> i32 {
    // SAFETY: The caller lends its store, input arrays and output slots for this call.
    unsafe {
        Request {
            store,
            root,
            direction,
            types,
            count,
            depth,
            limit,
            trail: false,
            edges,
            out,
        }
        .run(None, ptr::null_mut())
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_bfs_multi(
    store: Handle,
    ids: *const i64,
    n: i32,
    direction: Text,
    types: *const Text,
    count: i32,
    depth: i32,
    limit: i32,
    out: *mut Traversal,
    truncated: *mut bool,
) -> i32 {
    // SAFETY: The caller lends its store, input arrays and output slots for this call.
    unsafe {
        if !truncated.is_null() {
            write(truncated, false);
        }
        if ids.is_null() || n <= 0 {
            if !out.is_null() {
                write(out, Traversal::default());
            }
            return -1;
        }
        let seeds = Some(slice::from_raw_parts(ids, n as usize));
        let root = 0;
        Request {
            store,
            root,
            direction,
            types,
            count,
            depth,
            limit,
            trail: false,
            edges: 0,
            out,
        }
        .run(seeds, truncated)
    }
}
