//! C clients borrow the edge upsert statement directly. It must stay
//! addressable independently of rusqlite's evictable statement cache.
use crate::{
    ffi_output::{c_str, write},
    store_edges as edges, store_nodes,
    store_nodes_ffi::{bytes, error, param},
    store_rows::{Edge, Text},
    store_statement_cache::{Store, cached},
};
use rusqlite::ffi::*;
use std::{
    ffi::c_void,
    ptr::{self, null_mut},
};
unsafe extern "C" {
    fn store_edge_slot(s: Store) -> *mut *mut sqlite3_stmt;
    fn store_set_error(s: Store, message: Text);
    fn cbm_alloc(class: i32, n: usize) -> *mut c_void;
    fn cbm_realloc(class: i32, p: *mut c_void, n: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_prepare_edge_upsert(
    s: Store,
) -> *mut sqlite3_stmt {
    // SAFETY: The handle owns and finalizes this slot. Callers reset it before reuse.
    unsafe {
        let Some(db) = cached(s) else {
            return null_mut();
        };
        let slot = store_edge_slot(s);
        if (*slot).is_null() {
            if sqlite3_prepare_v2(
                db.handle(),
                c_str(edges::UPSERT),
                -1,
                slot,
                null_mut(),
            ) != SQLITE_OK
            {
                error(s, c"prepare");
                return null_mut();
            }
        } else {
            sqlite3_reset(*slot);
            sqlite3_clear_bindings(*slot);
        }
        *slot
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_insert_edge(s: Store, e: *const Edge) -> i64 {
    // SAFETY: The caller lends all strings. SQLite copies each binding and
    // RETURNING is reset before the surrounding transaction can commit.
    unsafe {
        let Some(e) = e.as_ref() else { return -1 };
        let stmt = cbm_store_prepare_edge_upsert(s);
        if stmt.is_null() {
            return -1;
        }
        let text = |i, v: Text| {
            sqlite3_bind_text(
                stmt,
                i,
                if v.is_null() { c_str(c"") } else { v },
                -1,
                SQLITE_TRANSIENT(),
            );
        };
        text(1, e.project);
        sqlite3_bind_int64(stmt, 2, e.source);
        sqlite3_bind_int64(stmt, 3, e.target);
        text(4, e.kind);
        text(
            5,
            if e.props.is_null() || *e.props == 0 {
                c_str(c"{}")
            } else {
                e.props
            },
        );
        let id = (sqlite3_step(stmt) == SQLITE_ROW)
            .then(|| sqlite3_column_int64(stmt, 0));
        sqlite3_reset(stmt);
        id.unwrap_or_else(|| error(s, c"insert_edge").into())
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_edges(p: *mut Edge, n: i32) {
    if p.is_null() {
        return;
    }
    // SAFETY: The caller returns n initialized rows with libc-owned strings.
    unsafe {
        for i in 0..n {
            let e = &*p.add(i as usize);
            for v in [e.project, e.kind, e.props] {
                libc::free(v.cast_mut().cast());
            }
        }
        libc::free(p.cast());
    }
}
use crate::store_param::Param;
unsafe fn find(
    s: Store,
    sql: &str,
    args: &[Param],
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Output slots are writable and the caller releases the array
    // and all duplicated fields together through cbm_store_free_edges.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        let Some(db) = (if sql == edges::URL {
            crate::store_statement_cache::connection(s)
        } else {
            cached(s)
        }) else {
            return -1;
        };
        let rows = match edges::list(db, sql, args) {
            Ok(v) => v,
            Err(op) => return error(s, op),
        };
        let n = rows.len();
        let p = libc::calloc(n.max(1), size_of::<Edge>()).cast::<Edge>();
        if p.is_null() {
            return -1;
        }
        for (i, row) in rows.into_iter().enumerate() {
            let mut failed = false;
            let [project, kind, props] = row.fields.map(|v| {
                let Some(v) = v else { return ptr::null() };
                let copy = libc::strdup(c_str(&v));
                failed |= copy.is_null();
                copy.cast_const()
            });
            write(
                p.add(i),
                Edge {
                    id: row.id,
                    source: row.source,
                    target: row.target,
                    project,
                    kind,
                    props,
                },
            );
            if failed {
                cbm_store_free_edges(p, i as i32 + 1);
                return -1;
            }
        }
        write(count, n as i32);
        write(out, p);
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_edges_by_source(
    s: Store,
    id: i64,
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends the filter and both output slots until return.
    unsafe { find(s, edges::SOURCE, &[Param::Integer(id)], out, count) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_edges_by_target(
    s: Store,
    id: i64,
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends the filter and both output slots until return.
    unsafe { find(s, edges::TARGET, &[Param::Integer(id)], out, count) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_edges_by_source_type(
    s: Store,
    id: i64,
    kind: Text,
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends the filter and both output slots until return.
    unsafe {
        find(
            s,
            edges::SOURCE_TYPE,
            &[Param::Integer(id), param(kind)],
            out,
            count,
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_edges_by_target_type(
    s: Store,
    id: i64,
    kind: Text,
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends the filter and both output slots until return.
    unsafe {
        find(
            s,
            edges::TARGET_TYPE,
            &[Param::Integer(id), param(kind)],
            out,
            count,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_edges_by_type(
    s: Store,
    project: Text,
    kind: Text,
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends the filter and both output slots until return.
    unsafe { find(s, edges::TYPE, &[param(project), param(kind)], out, count) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_edges_by_url_path(
    s: Store,
    project: Text,
    keyword: Text,
    out: *mut *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends the filter and both output slots until return.
    unsafe {
        let pattern = edges::pattern(bytes(keyword).unwrap_or_default());
        find(
            s,
            edges::URL,
            &[param(project), Param::Text(&pattern)],
            out,
            count,
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_count_edges(
    s: Store,
    project: Text,
) -> i32 {
    // SAFETY: All borrows end before the caller may release the store.
    unsafe {
        let Some(db) = cached(s) else { return 0 };
        store_nodes::count(
            db,
            "SELECT COUNT(*) FROM edges WHERE project = ?1;",
            &[param(project)],
        )
        .unwrap_or_else(|op| error(s, op))
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_count_edges_by_type(
    s: Store,
    project: Text,
    kind: Text,
) -> i32 {
    // SAFETY: The handle and input strings live through the statement.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        store_nodes::count(
            db,
            "SELECT COUNT(*) FROM edges WHERE project = ?1 AND type = ?2;",
            &[param(project), param(kind)],
        )
        .map(|n| n.max(0))
        .unwrap_or_else(|op| error(s, op))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_edges_by_project(
    s: Store,
    project: Text,
) -> i32 {
    // SAFETY: The handle and project live through the statement.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        store_nodes::delete(
            db,
            "DELETE FROM edges WHERE project = ?1;",
            &[param(project)],
            c"delete_edges_by_project",
        )
        .map_or_else(|op| error(s, op), |_| 0)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_edges_by_type(
    s: Store,
    project: Text,
    kind: Text,
) -> i32 {
    // SAFETY: The handle and input strings live through the statement.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        store_nodes::delete(
            db,
            "DELETE FROM edges WHERE project = ?1 AND type = ?2;",
            &[param(project), param(kind)],
            c"delete_edges_by_type",
        )
        .map_or_else(|op| error(s, op), |_| 0)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_node_degree(
    s: Store,
    id: i64,
    incoming: *mut i32,
    outgoing: *mut i32,
) {
    // SAFETY: Both optional destinations are writable for a single count.
    unsafe {
        let [a, b] = crate::store_statement_cache::connection(s)
            .map_or([0, 0], |db| edges::degree(db, id));
        if !incoming.is_null() {
            write(incoming, a)
        }
        if !outgoing.is_null() {
            write(outgoing, b)
        }
    }
}
const STORE: i32 = 10;
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_call_edges(
    src: *mut i64,
    tgt: *mut i64,
) {
    // SAFETY: The two arrays were allocated independently in the STORE class.
    unsafe {
        cbm_free(STORE, src.cast());
        cbm_free(STORE, tgt.cast())
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_fetch_call_edges(
    s: Store,
    project: Text,
    limit: i32,
    src: *mut *mut i64,
    tgt: *mut *mut i64,
    count: *mut i32,
    truncated: *mut bool,
) -> i32 {
    // SAFETY: Every provided output slot is writable. Keep both buffers
    // private until the complete scan succeeds, including on partial growth.
    unsafe {
        if !src.is_null() {
            write(src, null_mut())
        }
        if !tgt.is_null() {
            write(tgt, null_mut())
        }
        if !count.is_null() {
            write(count, 0)
        }
        if !truncated.is_null() {
            write(truncated, false)
        }
        if src.is_null() || tgt.is_null() || count.is_null() || project.is_null()
        {
            return -1;
        }
        let Some(db) = crate::store_statement_cache::connection(s) else {
            return -1;
        };
        let mut cap = 16;
        let mut n = 0;
        let mut arrays = [(); 2]
            .map(|_| cbm_alloc(STORE, cap * size_of::<i64>()).cast::<i64>());
        let oom = c"fetch_call_edges: out of memory";
        let result = if arrays.iter().any(|p| p.is_null()) {
            Err(oom)
        } else {
            edges::calls(db, param(project), limit, |a, b| {
                if n == cap {
                    cap *= 2;
                    for p in &mut arrays {
                        let new = cbm_realloc(
                            STORE,
                            (*p).cast(),
                            cap * size_of::<i64>(),
                        )
                        .cast::<i64>();
                        if new.is_null() {
                            return false;
                        }
                        *p = new;
                    }
                }
                write(arrays[0].add(n), a);
                write(arrays[1].add(n), b);
                n += 1;
                true
            })
        };
        match result {
            Ok(more) => {
                write(src, arrays[0]);
                write(tgt, arrays[1]);
                write(count, n as i32);
                if !truncated.is_null() {
                    write(truncated, more)
                }
                0
            }
            Err(op) => {
                cbm_store_free_call_edges(arrays[0], arrays[1]);
                if op == oom {
                    store_set_error(s, c_str(op));
                    -1
                } else {
                    error(s, op)
                }
            }
        }
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "edges_test.rs"]
mod store_edges;
