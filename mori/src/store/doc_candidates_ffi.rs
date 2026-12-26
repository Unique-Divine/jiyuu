use crate::{
    ffi_output::{c_str, write},
    store_doc_candidates::{Candidate, Query, replace},
    store_param::Param,
};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
};
type Store = *mut c_void;
type Text = *const c_char;
const STORE: i32 = 10;
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub(crate) section: Text,
    pub(crate) target: Text,
    pub(crate) rank: i32,
    pub(crate) score: f64,
    pub(crate) p: f64,
    pub(crate) evidence: Text,
}
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn store_set_error_sqlite(s: Store, op: Text);
    fn cbm_calloc(class: i32, n: usize) -> *mut c_void;
    fn cbm_mem_strdup(class: i32, p: Text) -> Text;
    fn cbm_free(class: i32, p: *mut c_void);
}
unsafe fn connection(s: Store) -> Option<Connection> {
    // SAFETY: The store owns this connection throughout each call.
    unsafe {
        let p = cbm_store_get_db(s);
        if p.is_null() {
            return None;
        }
        Connection::from_handle(p).ok()
    }
}
unsafe fn bytes<'a>(p: Text) -> &'a [u8] {
    // SAFETY: Only non-null, terminated inputs are passed here.
    unsafe { CStr::from_ptr(p) }.to_bytes()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_doc_candidates_replace(
    s: Store,
    project: Text,
    rows: *const Row,
    count: i32,
) -> i32 {
    if project.is_null() || count < 0 || count > 0 && rows.is_null() {
        return -1;
    }
    // SAFETY: The input array has count borrowed records. The query completes
    // while the store and all the non-null strings remain live.
    unsafe {
        let Some(db) = connection(s) else { return -1 };
        let input = (0..count).filter_map(|i| {
            let r = &*rows.add(i as usize);
            if r.section.is_null() || r.target.is_null() {
                return None;
            }
            Some(Candidate {
                section: bytes(r.section),
                target: bytes(r.target),
                rank: r.rank,
                score: r.score,
                p: r.p,
                evidence: if r.evidence.is_null() {
                    &[]
                } else {
                    bytes(r.evidence)
                },
            })
        });
        match replace(&db, Param::Text(bytes(project)), input) {
            Ok(()) => 0,
            Err(Some(op)) => {
                store_set_error_sqlite(s, c_str(op));
                let _ = db.execute_batch("ROLLBACK;");
                -1
            }
            Err(None) => {
                store_set_error_sqlite(s, c_str(c"exec"));
                -1
            }
        }
    }
}
unsafe fn query(
    s: Store,
    project: Text,
    kind: Query,
    key: Text,
    limit: i32,
    out: *mut *mut Row,
    count: *mut i32,
) -> i32 {
    if project.is_null() || out.is_null() || count.is_null() || limit <= 0 {
        return -1;
    }
    // SAFETY: Inputs remain live until read returns. Allocate the original
    // limit slots and transfer each copied string to the result owner.
    unsafe {
        let Some(db) = connection(s) else { return -1 };
        write(out, null_mut());
        write(count, 0);
        let rows = match kind.read(
            &db,
            Param::Text(bytes(project)),
            Param::Text(bytes(key)),
            limit,
        ) {
            Err(None) => return -2,
            Err(Some(op)) => {
                store_set_error_sqlite(s, c_str(op));
                return -1;
            }
            Ok(rows) => rows,
        };
        let Some(n) = (limit as usize).checked_mul(size_of::<Row>()) else {
            return -1;
        };
        let p = cbm_calloc(STORE, n).cast::<Row>();
        if p.is_null() {
            return -1;
        }
        for (i, r) in rows.iter().enumerate() {
            write(
                p.add(i),
                Row {
                    section: cbm_mem_strdup(STORE, c_str(&r.section)),
                    target: cbm_mem_strdup(STORE, c_str(&r.target)),
                    rank: r.rank,
                    score: r.score,
                    p: r.p,
                    evidence: cbm_mem_strdup(STORE, c_str(&r.evidence)),
                },
            );
        }
        write(out, p);
        write(count, rows.len() as i32)
    }
    0
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_doc_candidates_get(
    s: Store,
    project: Text,
    section: Text,
    target: Text,
    limit: i32,
    out: *mut *mut Row,
    count: *mut i32,
) -> i32 {
    let (kind, key) = match (section.is_null(), target.is_null()) {
        (false, true) => (Query::Section, section),
        (true, false) => (Query::Target, target),
        _ => return -1,
    };
    // SAFETY: Only the selected non-null key is read. Outputs are forwarded.
    unsafe { query(s, project, kind, key, limit, out, count) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_doc_candidates_for_path(
    s: Store,
    project: Text,
    path: Text,
    limit: i32,
    out: *mut *mut Row,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller lends a terminated path and writable outputs.
    unsafe {
        if path.is_null() || *path == 0 {
            return -1;
        }
        query(s, project, Query::Path, path, limit, out, count)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_doc_candidates_free(
    rows: *mut Row,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The result owns count initialized rows and their store-class strings.
    unsafe {
        for i in 0..count {
            let r = &*rows.add(i as usize);
            for p in [r.section, r.target, r.evidence] {
                cbm_free(STORE, p.cast_mut().cast())
            }
        }
        cbm_free(STORE, rows.cast())
    }
}
