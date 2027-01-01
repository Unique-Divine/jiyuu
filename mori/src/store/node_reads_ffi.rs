use super::store_node_reads::{self as node_reads, Query};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

type Store = *mut c_void;
type Text = *const c_char;

use super::store_rows::Node;
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: Store) -> *mut sqlite3;
    fn store_set_error_sqlite(store: Store, prefix: Text);
    fn cbm_qn_callable_base_len_named(qn: Text, name: Text) -> usize;
}

fn base_len(qn: &CStr, name: &CStr) -> usize {
    // SAFETY: Both arguments are terminated and borrowed for this call.
    unsafe { cbm_qn_callable_base_len_named(qn.as_ptr(), name.as_ptr()) }
}

unsafe fn bytes<'a>(s: Text) -> Option<&'a [u8]> {
    // SAFETY: Native inputs are terminated and borrowed only for this call.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_bytes())
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_node_free_fields(row: *mut Node) {
    // SAFETY: Each non-null field was allocated with malloc or strdup.
    unsafe {
        let Some(row) = row.as_mut() else {
            return;
        };
        for p in [
            &mut row.project,
            &mut row.label,
            &mut row.name,
            &mut row.qualified_name,
            &mut row.file_path,
            &mut row.properties,
        ] {
            libc::free((*p).cast_mut().cast());
            *p = ptr::null();
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_nodes(
    rows: *mut Node,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The caller returns count initialized native rows once.
    unsafe {
        for row in slice::from_raw_parts_mut(rows, count.max(0) as usize) {
            cbm_node_free_fields(row);
        }
        libc::free(rows.cast());
    }
}

pub(super) fn native_node(row: node_reads::Node) -> Result<Node, ()> {
    // SAFETY: Each optional field owns a terminated string. The caller
    // returns successful copies through cbm_node_free_fields.
    unsafe {
        let mut failed = false;
        let [project, label, name, qualified_name, file_path, properties] =
            row.fields.map(|field| {
                let Some(field) = field else {
                    return ptr::null();
                };
                let p = libc::strdup(crate::ffi_output::c_str(&field));
                failed |= p.is_null();
                p.cast_const()
            });
        let mut node = Node {
            id: row.id,
            project,
            label,
            name,
            qualified_name,
            file_path,
            start_line: row.start,
            end_line: row.end,
            properties,
        };
        if failed {
            cbm_node_free_fields(&mut node);
            return Err(());
        }
        Ok(node)
    }
}

unsafe fn read(
    store: Store,
    project: Text,
    query: Option<Query<'_>>,
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: Outputs are writable and the caller lends its store and input strings.
    let (Some(out), Some(count)) = (unsafe { (out.as_mut(), count.as_mut()) })
    else {
        return -1;
    };
    *out = ptr::null_mut();
    *count = 0;
    let Some(query) = query else {
        return -1;
    };
    // SAFETY: Neither the project nor the borrowed connection escapes.
    let (raw, project) = unsafe { (cbm_store_get_db(store), bytes(project)) };
    if raw.is_null() {
        return -1;
    }
    // SAFETY: The store owns this connection until the wrapper drops.
    let Ok(db) = (unsafe { Connection::from_handle(raw) }) else {
        return -1;
    };
    let result = match node_reads::read(&db, project, query, base_len) {
        Ok(rows) => rows,
        Err(prefix) => {
            // SAFETY: Error reporting is synchronous on the same live store.
            unsafe { store_set_error_sqlite(store, prefix.as_ptr()) };
            return -1;
        }
    };
    let Ok(n) = i32::try_from(result.len()) else {
        return -1;
    };
    // SAFETY: The native API also allocates a freeable array for empty reads.
    unsafe {
        let rows =
            libc::calloc(result.len().max(8), size_of::<Node>()).cast::<Node>();
        if rows.is_null() {
            return -1;
        }
        for (i, row) in result.into_iter().enumerate() {
            let Ok(node) = native_node(row) else {
                cbm_store_free_nodes(rows, i as i32);
                return -1;
            };
            crate::ffi_output::write(rows.add(i), node);
        }
        crate::ffi_output::write(out, rows);
        crate::ffi_output::write(count, n);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_find_nodes_by_file_overlap(
    store: Store,
    project: Text,
    file: Text,
    start: i32,
    end: i32,
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: Caller lends inputs and outputs through read.
    unsafe {
        read(
            store,
            project,
            Some(Query::Overlap(bytes(file), start, end)),
            out,
            count,
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_variant_spans_by_file(
    store: Store,
    project: Text,
    file: Text,
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: Caller lends inputs and outputs through read.
    unsafe {
        read(
            store,
            project,
            bytes(file)
                .filter(|_| !project.is_null())
                .map(Query::Variants),
            out,
            count,
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_nodes_by_qn_suffix(
    store: Store,
    project: Text,
    suffix: Text,
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: Caller lends inputs and outputs through read.
    unsafe { read(store, project, bytes(suffix).map(Query::Suffix), out, count) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_find_nodes_by_qn_base(
    store: Store,
    project: Text,
    base: Text,
    suffix: bool,
    out: *mut *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: Caller lends inputs and outputs through read.
    unsafe {
        read(
            store,
            project,
            bytes(base)
                .filter(|b| !b.is_empty())
                .map(|b| Query::Base(b, suffix)),
            out,
            count,
        )
    }
}
