use crate::store_doc_links_ffi::doc_links_table_state;
use crate::{
    ffi_output::{c_str, write},
    store_param::Param,
    store_projects as projects,
    store_statement_cache::{Store, cached},
};
use std::{
    ffi::{CStr, c_char},
    ptr::null_mut,
};
type Text = *const c_char;
unsafe extern "C" {
    fn iso_now(buf: *mut c_char, n: usize);
    fn cbm_store_generation_advance(s: Store) -> i32;
    fn store_set_error_sqlite(s: Store, op: Text);
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Project {
    pub(crate) name: Text,
    pub(crate) indexed_at: Text,
    pub(crate) root_path: Text,
}

fn native(row: projects::Project) -> Project {
    let [name, indexed_at, root_path] = row.map(|v| {
        v.map_or(null_mut(), |s| {
            // SAFETY: The source is terminated and each copy is returned to libc.
            unsafe { libc::strdup(c_str(&s)) }
        })
    });
    Project {
        name,
        indexed_at,
        root_path,
    }
}
unsafe fn param<'a>(p: Text) -> Param<'a> {
    if p.is_null() {
        return Param::Null;
    }
    // SAFETY: The caller lends this terminated string for the statement.
    Param::Text(unsafe { CStr::from_ptr(p) }.to_bytes())
}
unsafe fn status(s: Store, result: Result<(), Option<&'static CStr>>) -> i32 {
    if let Err(op) = result {
        if let Some(op) = op {
            // SAFETY: The store copies the static operation name and SQLite error.
            unsafe { store_set_error_sqlite(s, c_str(op)) }
        }
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_upsert_project(
    s: Store,
    name: Text,
    root: Text,
) -> i32 {
    // SAFETY: The caller retains the handle and strings through the savepoint.
    // iso_now terminates the timestamp in the provided buffer.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        let mut buf = [0; 64];
        iso_now(buf.as_mut_ptr(), buf.len());
        status(
            s,
            projects::upsert(
                db,
                param(name),
                param(root),
                param(buf.as_ptr()),
                || cbm_store_generation_advance(s) == 0,
                |op| store_set_error_sqlite(s, c_str(op)),
            ),
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_project(
    s: Store,
    name: Text,
    out: *mut Project,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The store owns the cache. out is writable for one record.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        match projects::get(db, param(name)) {
            Ok(Some(row)) => {
                write(out, native(row));
                0
            }
            Ok(None) => -2,
            Err(_) => status(s, Err(Some(c"prepare"))),
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_list_projects(
    s: Store,
    out: *mut *mut Project,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Both outputs are writable. Copy strings into a separate array
    // before releasing the borrowed statement cache.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        write(out, null_mut());
        write(count, 0);
        let rows = match projects::list(db) {
            Ok(rows) => rows,
            Err(op) => return status(s, Err(Some(op))),
        };
        let p = libc::calloc(rows.len().max(8), size_of::<Project>())
            .cast::<Project>();
        if p.is_null() {
            return -1;
        }
        let n = rows.len();
        for (i, r) in rows.into_iter().enumerate() {
            write(p.add(i), native(r))
        }
        write(out, p);
        write(count, n as i32)
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_project(s: Store, name: Text) -> i32 {
    if name.is_null() {
        return -1;
    }
    // SAFETY: The shared connection and name outlive this transaction.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        status(
            s,
            projects::delete(
                db,
                param(name),
                || doc_links_table_state(s),
                |op| store_set_error_sqlite(s, c_str(op)),
            ),
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_project_free_fields(p: *mut Project) {
    // SAFETY: The caller returns a live row containing three libc copies.
    unsafe {
        if let Some(row) = p.as_mut() {
            for v in [row.name, row.indexed_at, row.root_path] {
                libc::free(v.cast_mut().cast())
            }
            write(row, Project::default())
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_projects(
    p: *mut Project,
    count: i32,
) {
    if p.is_null() {
        return;
    }
    // SAFETY: Only the initialized prefix owns strings. The caller transfers
    // the whole libc allocation back after its last read.
    unsafe {
        for i in 0..count {
            cbm_project_free_fields(p.add(i as usize))
        }
        libc::free(p.cast())
    }
}
