use super::store_vector::{self as vector, DIM};
use rusqlite::{Connection, ffi::sqlite3};
use std::ffi::{CStr, CString, c_char, c_void};
use std::{ptr, slice};

type Text = *const c_char;

#[repr(C)]
pub(crate) struct Row {
    pub(crate) node_id: i64,
    pub(crate) name: Text,
    pub(crate) qualified_name: Text,
    pub(crate) file_path: Text,
    pub(crate) label: Text,
    pub(crate) score: f64,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(s: *mut c_void) -> *mut sqlite3;
    fn cbm_sem_sparse_random(token: Text, out: *mut f32);
    fn cbm_log(level: i32, message: Text, ...);
}

fn sparse(token: &CStr) -> [f32; DIM] {
    let mut values = [0.0; DIM];
    // SAFETY: The semantic indexer adds its eight entries to DIM floats.
    unsafe { cbm_sem_sparse_random(token.as_ptr(), values.as_mut_ptr()) };
    values
}

fn done(words: usize, fetch: i32, count: usize) {
    let values = [words, fetch as usize, count]
        .map(|n| CString::new(n.to_string()).expect("decimal"));
    // SAFETY: All keys and values remain live through the null-terminated call.
    unsafe {
        cbm_log(
            1,
            c"vector_search.done".as_ptr(),
            c"kw_count".as_ptr(),
            values[0].as_ptr(),
            c"fetch_limit".as_ptr(),
            values[1].as_ptr(),
            c"candidates".as_ptr(),
            values[2].as_ptr(),
            ptr::null::<c_char>(),
        )
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_vector_search(
    s: *mut c_void,
    project: Text,
    words: *const Text,
    n: i32,
    limit: i32,
    out: *mut *mut Row,
    count: *mut i32,
) -> i32 {
    // SAFETY: Caller supplies two writable outputs.
    let (Some(out), Some(count)) = (unsafe { (out.as_mut(), count.as_mut()) })
    else {
        return -1;
    };
    *out = ptr::null_mut();
    *count = 0;
    if s.is_null() || project.is_null() || words.is_null() || n <= 0 {
        return -1;
    }
    // SAFETY: The caller lends a live store, project and n keyword pointers.
    let (raw, project, words) = unsafe {
        (
            cbm_store_get_db(s),
            CStr::from_ptr(project),
            slice::from_raw_parts(words, n as usize),
        )
    };
    if raw.is_null() {
        return -1;
    }
    // SAFETY: This connection wrapper borrows the caller's database.
    let Ok(db) = (unsafe { Connection::from_handle(raw) }) else {
        return -1;
    };
    let words = words.iter().filter(|p| !p.is_null()).map(|&p| {
        // SAFETY: Non-null keywords are terminated strings borrowed for this call.
        unsafe { CStr::from_ptr(p) }
    });
    let candidates =
        match vector::search(&db, project, words, limit, sparse, done) {
            Ok(Some(v)) => v,
            Ok(None) => return -2,
            Err(err) => {
                eprintln!("vector_search: {err}");
                return -1;
            }
        };
    if candidates.is_empty() {
        return 0;
    }
    // SAFETY: Only the matching free export reclaims these rows and their strings.
    unsafe {
        let rows =
            libc::calloc(candidates.len(), size_of::<Row>()).cast::<Row>();
        if rows.is_null() {
            return -1;
        }
        for (i, candidate) in candidates.into_iter().enumerate() {
            let fields = candidate.fields.map(|field| {
                libc::strdup(crate::ffi_output::c_str(&field)).cast_const()
            });
            let [name, qualified_name, file_path, label] = fields;
            rows.add(i).write(Row {
                node_id: candidate.id,
                name,
                qualified_name,
                file_path,
                label,
                score: candidate.score,
            });
            if fields.iter().any(|p| p.is_null()) {
                cbm_store_free_vector_results(rows, i as i32 + 1);
                *count = 0;
                return -1;
            }
            *count += 1;
        }
        crate::ffi_output::written(rows, *count as usize);
        crate::ffi_output::write(out, rows);
        crate::ffi_output::written(count, 1);
    }
    0
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_vector_results(
    rows: *mut Row,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The caller returns the array once with its original row count.
    unsafe {
        for row in slice::from_raw_parts(rows, count.max(0) as usize) {
            for p in [row.name, row.qualified_name, row.file_path, row.label] {
                libc::free(p.cast_mut().cast());
            }
        }
        libc::free(rows.cast());
    }
}
