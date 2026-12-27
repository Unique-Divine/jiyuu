//! The caller owns each returned node. Page storage belongs to the caller,
//! while list arrays are released by cbm_store_free_nodes.
use crate::{
    ffi_output::{c_str, write},
    store_node_reads,
    store_node_reads_ffi::{cbm_node_free_fields, native_node},
    store_nodes as nodes,
    store_param::Param,
    store_rows::{Node, Text},
    store_statement_cache::{Store, cached},
};
use std::{
    ffi::{CStr, c_void},
    ptr::{self, null_mut},
};

unsafe extern "C" {
    fn store_set_error_sqlite(s: Store, op: Text);
    fn store_set_error(s: Store, msg: Text);
    fn read_batch_renew(s: Store);
    fn cbm_alloc(class: i32, n: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
}
pub(super) unsafe fn bytes<'a>(s: Text) -> Option<&'a [u8]> {
    // SAFETY: Non-null input fields are borrowed C strings.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s).to_bytes() })
}
pub(super) unsafe fn param<'a>(s: Text) -> Param<'a> {
    // SAFETY: The caller retains the string through the SQLite statement.
    unsafe { bytes(s) }.map_or(Param::Null, Param::Text)
}
pub(super) unsafe fn error(s: Store, op: &CStr) -> i32 {
    // SAFETY: The store copies the diagnostic immediately.
    unsafe { store_set_error_sqlite(s, c_str(op)) }
    -1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_upsert_node(s: Store, p: *const Node) -> i64 {
    // SAFETY: The record, text and store remain live through this statement.
    unsafe {
        let (Some(db), Some(n)) = (cached(s), p.as_ref()) else {
            return -1;
        };
        let text = |v| Param::Text(bytes(v).unwrap_or_default());
        let props = bytes(n.properties)
            .filter(|s| !s.is_empty())
            .unwrap_or(b"{}");
        nodes::upsert(
            db,
            [
                text(n.project),
                text(n.label),
                text(n.name),
                text(n.qualified_name),
                text(n.file_path),
                Param::Integer(n.start_line.into()),
                Param::Integer(n.end_line.into()),
                Param::Text(props),
            ],
        )
        .unwrap_or_else(|op| i64::from(error(s, op)))
    }
}
unsafe fn one(s: Store, sql: &str, args: &[Param], out: *mut Node) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller provides a writable record. Each field transferred
    // here is released by the existing cbm_node_free_fields function.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        match nodes::find(db, sql, args) {
            Ok(Some(node)) => match native_node(node) {
                Ok(row) => {
                    write(out, row);
                    0
                }
                Err(()) => -1,
            },
            Ok(None) => -2,
            Err(op) => error(s, op),
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_node_by_id(
    s: Store,
    id: i64,
    out: *mut Node,
) -> i32 {
    // SAFETY: The native caller supplies one writable node.
    unsafe { one(s, nodes::BY_ID, &[Param::Integer(id)], out) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_node_by_qn(
    s: Store,
    p: Text,
    qn: Text,
    out: *mut Node,
) -> i32 {
    // SAFETY: Keys are borrowed and the output spans one node.
    unsafe { one(s, nodes::BY_QN, &[param(p), param(qn)], out) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_node_by_qn_any(
    s: Store,
    qn: Text,
    out: *mut Node,
) -> i32 {
    // SAFETY: The key is borrowed and the output spans one node.
    unsafe { one(s, nodes::ANY_QN, &[param(qn)], out) }
}

unsafe fn copy(
    rows: Vec<store_node_reads::Node>,
    out: *mut Node,
) -> Result<(), ()> {
    for (i, node) in rows.into_iter().enumerate() {
        // SAFETY: The output spans the whole input. Before index i all records
        // are initialized and can be released if a field allocation fails.
        unsafe {
            let Ok(native) = native_node(node) else {
                for j in 0..i {
                    cbm_node_free_fields(out.add(j))
                }
                return Err(());
            };
            write(out.add(i), native);
        }
    }
    Ok(())
}

unsafe fn many(
    s: Store,
    sql: &str,
    args: &[Param],
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Outputs remain empty until the separately allocated array
    // contains only complete records.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        let Some(db) = cached(s) else { return -1 };
        let rows = match nodes::list(db, sql, args) {
            Ok(rows) => rows,
            Err(op) => return error(s, op),
        };
        let n = rows.len();
        let p = libc::calloc(n.max(1), size_of::<Node>()).cast::<Node>();
        if p.is_null() {
            return -1;
        }
        if copy(rows, p).is_err() {
            libc::free(p.cast());
            return -1;
        }
        write(out, p);
        write(count, n as i32);
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_nodes(
    s: Store,
    p: Text,
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: Forward the borrowed project and writable result slots.
    unsafe { many(s, nodes::ALL, &[param(p)], out, count) }
}
macro_rules! filtered {
    ($name:ident,$sql:ident) => {
        #[unsafe(no_mangle)]
        pub(crate) unsafe extern "C" fn $name(
            s: Store,
            p: Text,
            key: Text,
            out: *mut *mut Node,
            count: *mut i32,
        ) -> i32 {
            // SAFETY: Both strings are borrowed until the array is copied.
            unsafe { many(s, nodes::$sql, &[param(p), param(key)], out, count) }
        }
    };
}
filtered!(cbm_store_find_nodes_by_name, NAME);
filtered!(cbm_store_find_nodes_by_label, LABEL);
filtered!(cbm_store_find_nodes_by_file, FILE);
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_count_nodes(s: Store, p: Text) -> i32 {
    // SAFETY: The project and store are live for the count.
    unsafe {
        let Some(db) = cached(s) else { return 0 };
        nodes::count(db, nodes::COUNT, &[param(p)])
            .unwrap_or_else(|op| error(s, op))
    }
}
pub(super) unsafe fn delete(
    s: Store,
    sql: &str,
    args: &[Param],
    op: &'static CStr,
) -> i32 {
    // SAFETY: All native inputs remain valid through the statement.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        nodes::delete(db, sql, args, op).map_or_else(|op| error(s, op), |_| 0)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_nodes_by_project(
    s: Store,
    p: Text,
) -> i32 {
    // SAFETY: The caller lends the project through deletion.
    unsafe {
        delete(
            s,
            "DELETE FROM nodes WHERE project = ?1;",
            &[param(p)],
            c"delete_nodes_by_project",
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_nodes_by_file(
    s: Store,
    p: Text,
    file: Text,
) -> i32 {
    // SAFETY: The caller lends the project and file through deletion.
    unsafe {
        delete(
            s,
            "DELETE FROM nodes WHERE project = ?1 AND file_path = ?2;",
            &[param(p), param(file)],
            c"delete_nodes_by_file",
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_nodes_by_label(
    s: Store,
    p: Text,
    label: Text,
) -> i32 {
    // SAFETY: The caller lends the project and label through deletion.
    unsafe {
        delete(
            s,
            "DELETE FROM nodes WHERE project = ?1 AND label = ?2;",
            &[param(p), param(label)],
            c"delete_nodes_by_label",
        )
    }
}

struct Scan {
    store: Store,
    scan: nodes::Scan,
}
const STORE: i32 = 10;
#[cfg(feature = "native-engine-test-seams")]
static PAGES: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(-1);
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_store_node_scan_test_fail_page_after(n: i32) {
    PAGES.store(n, std::sync::atomic::Ordering::SeqCst)
}
fn injected() -> bool {
    #[cfg(feature = "native-engine-test-seams")]
    {
        use std::sync::atomic::Ordering::SeqCst;
        let mut n = PAGES.load(SeqCst);
        while n >= 0 {
            match PAGES.compare_exchange_weak(n, n - 1, SeqCst, SeqCst) {
                Ok(_) => return n == 0,
                Err(actual) => n = actual,
            }
        }
    }
    false
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_node_scan_open(
    store: Store,
    project: Text,
    label: Text,
) -> *mut Scan {
    // SAFETY: The store lives until close. Scan::open owns copies of both
    // keys and any eager rows, and keeps no cursor open between calls.
    unsafe {
        let Some(db) = crate::store_statement_cache::connection(store) else {
            return null_mut();
        };
        let p = cbm_alloc(STORE, size_of::<Scan>()).cast::<Scan>();
        if p.is_null() {
            return null_mut();
        }
        p.write(Scan {
            store,
            scan: nodes::Scan::open(db, bytes(project), bytes(label), || {
                read_batch_renew(store)
            }),
        });
        p
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_node_scan_paged(p: *const Scan) -> bool {
    // SAFETY: A non-null pointer denotes a live scan.
    unsafe { p.as_ref() }.is_some_and(|s| s.scan.paged())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_node_scan_next(
    p: *mut Scan,
    out: *mut Node,
    max: i32,
    count: *mut i32,
) -> i32 {
    if count.is_null() {
        return -1;
    }
    // SAFETY: This call has exclusive use of the scan, its store remains
    // alive and the output buffer holds up to max records.
    unsafe {
        write(count, 0);
        if p.is_null() || max <= 0 {
            return 0;
        }
        if out.is_null() {
            return -1;
        }
        let Scan { store, scan } = &mut *p;
        let s = *store;
        let Some(db) = crate::store_statement_cache::connection(s) else {
            return -1;
        };
        let rows = scan.next(db, max as usize, || {
            if injected() {
                store_set_error(
                    s,
                    c_str(c"node scan aborted: injected page failure"),
                );
                return Err(c"");
            }
            read_batch_renew(s);
            Ok(())
        });
        match rows {
            Err(op) if op.is_empty() => -1,
            Err(op) => error(s, op),
            Ok(rows) => {
                let n = rows.len();
                if copy(rows, out).is_err() {
                    return -1;
                }
                write(count, n as i32);
                0
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_node_scan_close(p: *mut Scan) {
    if p.is_null() {
        return;
    }
    // SAFETY: The caller transfers the scan once. Drop any unconsumed eager
    // rows and the file key before releasing the STORE allocation.
    unsafe {
        ptr::drop_in_place(p);
        cbm_free(STORE, p.cast())
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "nodes_test.rs"]
mod store_nodes;
