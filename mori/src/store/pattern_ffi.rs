//! Search request decoding and the optional native row-reader callback.
use super::store_node_reads_ffi::cbm_node_free_fields;
use super::store_pattern::{Filters, glob, hints, prefix};
use super::store_rows::{Node, Text};
use crate::ffi_output::{c_str, write};
use rusqlite::ffi::{self, sqlite3, sqlite3_stmt};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr,
    sync::Mutex,
};
type Handle = *mut c_void;
type Reader = unsafe extern "C" fn(
    *mut sqlite3,
    Text,
    Text,
    *const Text,
    i32,
    *mut i32,
    Handle,
    unsafe extern "C" fn(Handle, *mut sqlite3_stmt),
    unsafe extern "C" fn(Handle, Text),
) -> i32;
static READER: Mutex<Option<Reader>> = Mutex::new(None);

#[repr(C)]
pub(crate) struct Params {
    pub(crate) project: Text,
    pub(crate) label: Text,
    pub(crate) name: Text,
    pub(crate) qn: Text,
    pub(crate) file: Text,
    pub(crate) rel: Text,
    pub(crate) direction: Text,
    pub(crate) min: i32,
    pub(crate) max: i32,
    pub(crate) limit: i32,
    pub(crate) offset: i32,
    pub(crate) exclude_entry: bool,
    pub(crate) connected: bool,
    pub(crate) sort: Text,
    pub(crate) sensitive: bool,
    pub(crate) excluded: *const Text,
    pub(crate) kind: Text,
    pub(crate) namespace: Text,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct Row {
    pub(crate) node: Node,
    pub(crate) inbound: i32,
    pub(crate) outbound: i32,
    pub(crate) names: *mut Text,
    pub(crate) n: i32,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct Output {
    pub(crate) rows: *mut Row,
    pub(crate) count: i32,
    pub(crate) total: i32,
}
struct Scan {
    store: Handle,
    rows: Vec<Row>,
}
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: Handle) -> *mut sqlite3;
    fn store_set_error_sqlite(store: Handle, msg: Text);
    fn store_graph_mem(store: Handle) -> Handle;
    fn cbm_regcomp(regex: Handle, pattern: Text, flags: i32) -> i32;
    fn cbm_regfree(regex: Handle);
    fn cbm_log(level: i32, msg: Text, ...);
}

fn valid(pattern: &CStr, sensitive: bool) -> bool {
    // The opaque compat_regex.h buffer is 256 bytes.
    let mut buffer = [0u64; 32];
    let re = buffer.as_mut_ptr().cast();
    // SAFETY: The aligned buffer and pattern live through compilation and free.
    unsafe {
        if cbm_regcomp(re, c_str(pattern), if sensitive { 5 } else { 7 }) != 0 {
            return false;
        }
        cbm_regfree(re);
    }
    true
}

unsafe fn text<'a>(p: Text) -> Option<&'a CStr> {
    // SAFETY: All non-null request fields are terminated and live until return.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) })
}

unsafe fn filters(p: &Params) -> Filters<'_> {
    // SAFETY: Request fields and the null-terminated exclusion list stay borrowed.
    unsafe {
        let excluded = if p.excluded.is_null() {
            None
        } else {
            let mut labels = Vec::new();
            while let Some(label) = text(*p.excluded.add(labels.len())) {
                labels.push(label);
            }
            Some(labels)
        };
        Filters {
            project: text(p.project),
            label: text(p.label),
            name: text(p.name),
            qn: text(p.qn),
            file: text(p.file),
            rel: text(p.rel),
            kind: text(p.kind),
            namespace: text(p.namespace),
            min: p.min,
            max: p.max,
            limit: p.limit,
            offset: p.offset,
            sensitive: p.sensitive,
            exclude_entry: p.exclude_entry,
            excluded,
        }
    }
}

fn duplicate(bytes: Vec<u8>) -> *mut c_char {
    let Ok(s) = CString::new(bytes) else {
        return ptr::null_mut();
    };
    // SAFETY: strdup returns storage compatible with the native free function.
    unsafe { libc::strdup(c_str(&s)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_glob_to_like(p: Text) -> *mut c_char {
    // SAFETY: The caller lends its pattern until the copy is complete.
    unsafe { text(p) }.map_or(ptr::null_mut(), |s| duplicate(glob(s.to_bytes())))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_extract_like_hints(
    p: Text,
    out: *mut Text,
    max: i32,
) -> i32 {
    // SAFETY: The caller lends its pattern and space for max pointers.
    unsafe {
        let Some(s) = text(p) else { return 0 };
        if out.is_null() || max <= 0 {
            return 0;
        }
        let parts = hints(s.to_bytes(), max as usize);
        let n = parts.len();
        for (i, part) in parts.into_iter().enumerate() {
            write(out.add(i), duplicate(part).cast_const());
        }
        n as i32
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_regex_anchored_prefix(
    p: Text,
    out: *mut u8,
    size: i32,
) -> i32 {
    if size <= 0 || out.is_null() {
        return 0;
    }
    // SAFETY: Reserve the last byte for NUL. The caller owns size writable bytes.
    unsafe {
        let pre =
            prefix(text(p).unwrap_or_default().to_bytes(), size as usize - 1);
        ptr::copy(pre.as_ptr(), out, pre.len());
        *out.add(pre.len()) = 0;
        crate::ffi_output::written(out, pre.len() + 1);
        pre.len() as i32
    }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_store_set_pattern_search_reader(
    reader: Option<Reader>,
) {
    *READER.lock().unwrap_or_else(|e| e.into_inner()) = reader;
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_search_free(out: *mut Output) {
    // SAFETY: Results and optional connected names are native allocations.
    unsafe {
        let Some(out) = out.as_mut() else { return };
        for i in 0..out.count {
            let r = &mut *out.rows.add(i as usize);
            cbm_node_free_fields(&mut r.node);
            for j in 0..r.n {
                libc::free((*r.names.add(j as usize)).cast_mut().cast());
            }
            libc::free(r.names.cast());
        }
        libc::free(out.rows.cast());
        write(out, Output::default());
    }
}

unsafe extern "C" fn append(ctx: Handle, stmt: *mut sqlite3_stmt) {
    // SAFETY: The synchronous reader supplies a live row with eleven columns.
    // Copy every string before the next step invalidates SQLite's pointers.
    unsafe {
        let scan = &mut *ctx.cast::<Scan>();
        let field = |i| {
            let p: Text = ffi::sqlite3_column_text(stmt, i).cast();
            if p.is_null() {
                ptr::null()
            } else {
                libc::strdup(p).cast_const()
            }
        };
        scan.rows.push(Row {
            node: Node {
                id: ffi::sqlite3_column_int64(stmt, 0),
                project: field(1),
                label: field(2),
                name: field(3),
                qualified_name: field(4),
                file_path: field(5),
                start_line: ffi::sqlite3_column_int(stmt, 6),
                end_line: ffi::sqlite3_column_int(stmt, 7),
                properties: field(8),
            },
            inbound: ffi::sqlite3_column_int(stmt, 9),
            outbound: ffi::sqlite3_column_int(stmt, 10),
            ..Row::default()
        });
    }
}
unsafe extern "C" fn error(ctx: Handle, msg: Text) {
    // SAFETY: The reader reports errors before finalizing the active statement.
    unsafe { store_set_error_sqlite((*ctx.cast::<Scan>()).store, msg) }
}

unsafe fn query(
    db: *mut sqlite3,
    count: Text,
    page: Text,
    values: &[Text],
    total: &mut i32,
    ctx: Handle,
) -> i32 {
    // SAFETY: All SQL and bind buffers live through both statements. Finalize
    // each successfully prepared statement before leaving its iteration.
    unsafe {
        for (sql, is_count) in [(count, true), (page, false)] {
            let mut stmt = ptr::null_mut();
            if ffi::sqlite3_prepare_v2(db, sql, -1, &mut stmt, ptr::null_mut())
                != ffi::SQLITE_OK
            {
                if is_count {
                    continue;
                }
                error(ctx, c_str(c"search prepare"));
                return -1;
            }
            for (i, &p) in values.iter().enumerate() {
                ffi::sqlite3_bind_text(
                    stmt,
                    i as i32 + 1,
                    p,
                    -1,
                    ffi::SQLITE_STATIC(),
                );
            }
            if is_count {
                if ffi::sqlite3_step(stmt) == ffi::SQLITE_ROW {
                    *total = ffi::sqlite3_column_int(stmt, 0);
                }
            } else {
                loop {
                    match ffi::sqlite3_step(stmt) {
                        ffi::SQLITE_ROW => append(ctx, stmt),
                        ffi::SQLITE_DONE => break,
                        _ => {
                            error(ctx, c_str(c"row scan aborted"));
                            ffi::sqlite3_finalize(stmt);
                            return -1;
                        }
                    }
                }
            }
            ffi::sqlite3_finalize(stmt);
        }
    }
    0
}
unsafe fn search(
    store: Handle,
    p: *const Params,
    out: *mut Output,
    reader: Option<Reader>,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller lends one exclusive store and request. The reader
    // uses the connection, callback context and strings only during this call.
    unsafe {
        write(out, Output::default());
        let db = cbm_store_get_db(store);
        if db.is_null() || p.is_null() {
            return -1;
        }
        let f = filters(&*p);
        let plan =
            f.plan(f.degree() && !store_graph_mem(store).is_null(), valid);
        let (Ok(total), Ok(page)) =
            (CString::new(plan.total), CString::new(plan.page))
        else {
            return -1;
        };
        let Ok(args) = plan
            .values
            .into_iter()
            .map(CString::new)
            .collect::<Result<Vec<_>, _>>()
        else {
            return -1;
        };
        let values: Vec<_> = args.iter().map(|s| c_str(s)).collect();
        let mut scan = Scan {
            store,
            rows: Vec::new(),
        };
        let ctx = ptr::from_mut(&mut scan).cast();
        let mut result = Output::default();
        let rc = if let Some(reader) = reader {
            crate::ffi_output::rows(&values);
            let status = reader(
                db,
                c_str(&total),
                c_str(&page),
                values.as_ptr(),
                values.len() as i32,
                &mut result.total,
                ctx,
                append,
                error,
            );
            cbm_log(
                0,
                c_str(c"search_graph.reader"),
                c_str(c"mode"),
                c_str(c"pattern"),
                c_str(c"backend"),
                c_str(c"rust"),
                ptr::null::<c_char>(),
            );
            status
        } else {
            query(
                db,
                c_str(&total),
                c_str(&page),
                &values,
                &mut result.total,
                ctx,
            )
        };
        if !scan.rows.is_empty() {
            result.rows = libc::calloc(scan.rows.len(), size_of::<Row>()).cast();
            if result.rows.is_null() {
                for row in &mut scan.rows {
                    cbm_node_free_fields(&mut row.node);
                }
                return -1;
            }
            result.count = scan.rows.len() as i32;
            ptr::copy_nonoverlapping(
                scan.rows.as_ptr(),
                result.rows,
                scan.rows.len(),
            );
            crate::ffi_output::written(result.rows, scan.rows.len());
        }
        write(out, result);
        rc
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_search(
    store: Handle,
    p: *const Params,
    out: *mut Output,
) -> i32 {
    // SAFETY: Forward the native request and output under the search contract.
    unsafe { search(store, p, out, None) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_search_pattern(
    store: Handle,
    p: *const Params,
    out: *mut Output,
) -> i32 {
    let reader = *READER.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: The registered reader returns before the borrowed inputs expire.
    unsafe { search(store, p, out, reader) }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "search_test.rs"]
mod store_search;
