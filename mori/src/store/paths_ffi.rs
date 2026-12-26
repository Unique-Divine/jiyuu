use crate::{
    ffi_output::{c_str, write},
    store_nodes_ffi::{bytes, error, param},
    store_param::Param,
    store_paths as paths,
    store_rows::Text,
    store_statement_cache::{Store, connection},
};
use std::{
    ffi::{CString, c_char},
    ptr::null_mut,
};
type Strings = *mut *mut c_char;
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_free_dependent_files(p: Strings, n: i32) {
    if p.is_null() {
        return;
    }
    // SAFETY: The caller returns n initialized strdup copies and their array.
    unsafe {
        for i in 0..n {
            libc::free((*p.add(i as usize)).cast())
        }
        libc::free(p.cast())
    }
}
unsafe fn output(rows: Vec<CString>, out: *mut Strings, count: *mut i32) -> i32 {
    // SAFETY: Both slots are writable and ownership transfers after all copies succeed.
    unsafe {
        let n = rows.len();
        let p = libc::calloc(n.max(1), size_of::<*mut c_char>())
            .cast::<*mut c_char>();
        if p.is_null() {
            return -1;
        }
        for (i, v) in rows.iter().enumerate() {
            let copy = libc::strdup(c_str(v));
            if copy.is_null() {
                cbm_store_free_dependent_files(p, i as i32);
                return -1;
            }
            write(p.add(i), copy);
        }
        write(out, p);
        write(count, n as i32);
        0
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_list_files(
    s: Store,
    project: Text,
    out: *mut Strings,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller supplies writable output slots and a borrowed project.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        if project.is_null() {
            return -1;
        }
        let Some(db) = connection(s) else { return -1 };
        match paths::names(db, paths::FILES, &[param(project)]) {
            Ok(rows) => output(rows, out, count),
            Err(op) if !op.is_empty() => error(s, op),
            Err(_) => -1,
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_node_neighbor_names(
    s: Store,
    id: i64,
    limit: i32,
    callers: *mut Strings,
    a: *mut i32,
    callees: *mut Strings,
    b: *mut i32,
) -> i32 {
    // SAFETY: All four slots are writable. Each direction is best effort.
    unsafe {
        let Some(db) = connection(s) else { return -1 };
        for (sql, out, count) in
            [(paths::CALLERS, callers, a), (paths::CALLEES, callees, b)]
        {
            write(out, null_mut());
            write(count, 0);
            if let Ok(rows) = paths::names(
                db,
                sql,
                &[Param::Integer(id), Param::Integer(limit.into())],
            ) {
                output(rows, out, count);
            }
        }
        0
    }
}
unsafe fn related(
    s: Store,
    project: Text,
    files: *const Text,
    n: i32,
    out: *mut Strings,
    count: *mut i32,
    partners: bool,
) -> i32 {
    // SAFETY: The caller lends n terminated file paths and two output slots.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        if n == 0 {
            return 0;
        }
        if n < 0 || project.is_null() || files.is_null() {
            return -1;
        }
        let Some(db) = connection(s) else { return -1 };
        let Some(input) = (0..n)
            .map(|i| bytes(*files.add(i as usize)))
            .collect::<Option<Vec<_>>>()
        else {
            return -1;
        };
        match paths::related(db, param(project), &input, partners) {
            Ok(rows) if rows.is_empty() => 0,
            Ok(rows) => output(rows, out, count),
            Err(op) if !op.is_empty() => error(s, op),
            Err(_) => -1,
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_get_dependent_files(
    s: Store,
    project: Text,
    files: *const Text,
    n: i32,
    out: *mut Strings,
    count: *mut i32,
) -> i32 {
    // SAFETY: Forward the caller's arrays unchanged.
    unsafe { related(s, project, files, n, out, count, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_get_variant_partner_files(
    s: Store,
    project: Text,
    files: *const Text,
    n: i32,
    out: *mut Strings,
    count: *mut i32,
) -> i32 {
    // SAFETY: Forward the caller's arrays unchanged.
    unsafe { related(s, project, files, n, out, count, true) }
}
