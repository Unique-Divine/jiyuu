//! File hash and language server records use libc for caller-owned copies.
use crate::{
    ffi_output::{c_str, write, written},
    store_file_records::{self as records, FileHash, Surface},
    store_param::Param,
    store_statement_cache::{Store, cached},
};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null_mut},
};
type Text = *const c_char;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct HashRow {
    pub(crate) text: [Text; 3],
    pub(crate) mtime_ns: i64,
    pub(crate) size: i64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct SurfaceRow {
    /// The project, the path, the digest and the surface.
    text: [Text; 4],
    bloom: *const c_void,
    len: i32,
    config: Text,
}

impl SurfaceRow {
    pub(crate) fn path(&self) -> Text {
        self.text[1]
    }

    pub(crate) fn digest(&self) -> Text {
        self.text[2]
    }

    pub(crate) fn json(&self) -> Text {
        self.text[3]
    }
}
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn store_set_error_sqlite(s: Store, op: Text);
}

unsafe fn connection(s: Store) -> Option<Connection> {
    // SAFETY: Return only a non-owning borrow of the live store.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return None;
        }
        Connection::from_handle(db).ok()
    }
}
unsafe fn param<'a>(p: Text) -> Param<'a> {
    if p.is_null() {
        return Param::Null;
    }
    // SAFETY: The key is a terminated string retained through the statement.
    Param::Text(unsafe { CStr::from_ptr(p) }.to_bytes())
}
unsafe fn status(s: Store, result: Result<(), &'static CStr>) -> i32 {
    if let Err(op) = result {
        if op.is_empty() {
            return -1;
        }
        // SAFETY: The store copies the diagnostic before returning.
        unsafe { store_set_error_sqlite(s, c_str(op)) }
        return -1;
    }
    0
}
impl HashRow {
    unsafe fn input<'a>(&self) -> FileHash<Param<'a>> {
        // SAFETY: Non-null fields are borrowed for the duration of the write.
        FileHash {
            text: self.text.map(|p| unsafe { param(p) }),
            mtime_ns: self.mtime_ns,
            size: self.size,
        }
    }
    fn from_row(row: FileHash<Option<CString>>) -> Self {
        // SAFETY: Each copy belongs to the caller and is released by clear_file_hash.
        let text = row.text.map(|s| {
            s.map_or(ptr::null(), |v| unsafe { libc::strdup(c_str(&v)) })
        });
        Self {
            text,
            mtime_ns: row.mtime_ns,
            size: row.size,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_upsert_file_hash(
    s: Store,
    project: Text,
    path: Text,
    hash: Text,
    mtime_ns: i64,
    size: i64,
) -> i32 {
    // SAFETY: All input strings and the store stay live through the write.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        let row = HashRow {
            text: [project, path, hash],
            mtime_ns,
            size,
        };
        status(s, records::upsert(db, row.input()))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_upsert_file_hash_batch(
    s: Store,
    rows: *const HashRow,
    count: i32,
) -> i32 {
    if count == 0 {
        return 0;
    }
    if rows.is_null() || count < 0 {
        return -1;
    }
    // SAFETY: The array spans count hash records, borrowed through commit.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        let input = (0..count).map(|i| (*rows.add(i as usize)).input());
        status(
            s,
            records::batch(
                db,
                input,
                |row| records::upsert(db, row),
                |op| store_set_error_sqlite(s, c_str(op)),
            ),
        )
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_inputs_moved(
    s: Store,
    project: Text,
) -> bool {
    // SAFETY: The store and project outlive the probe.
    unsafe {
        !project.is_null()
            && connection(s)
                .is_some_and(|db| records::moved(&db, param(project)))
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_file_hash(
    s: Store,
    project: Text,
    path: Text,
    out: *mut HashRow,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller provides a writable record and borrowed keys.
    unsafe {
        write(out, HashRow::default());
        if project.is_null() || path.is_null() {
            return -1;
        }
        let Some(db) = connection(s) else { return -1 };
        match records::get(&db, param(project), param(path)) {
            Ok(Some(row)) => {
                let row = HashRow::from_row(row);
                write(out, row);
                if row.text.iter().any(|p| p.is_null()) {
                    cbm_store_clear_file_hash(out);
                    return -1;
                }
                0
            }
            Ok(None) => -2,
            Err(op) => status(s, Err(op)),
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_file_hashes(
    s: Store,
    project: Text,
    out: *mut *mut HashRow,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Each result gets its own libc copies. The caller supplies two
    // writable output slots and owns the array on success.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        let Some(db) = cached(s) else { return -1 };
        let rows = match records::list(db, param(project)) {
            Ok(rows) => rows,
            Err(op) => return status(s, Err(op)),
        };
        let n = rows.len();
        let p = libc::calloc(n.max(1), size_of::<HashRow>()).cast::<HashRow>();
        if p.is_null() {
            return -1;
        }
        for (i, row) in rows.into_iter().enumerate() {
            write(p.add(i), HashRow::from_row(row))
        }
        write(out, p);
        write(count, n as i32);
    }
    0
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_clear_file_hash(row: *mut HashRow) {
    // SAFETY: The caller returns one live record with libc-owned fields.
    unsafe {
        if let Some(row) = row.as_mut() {
            for s in row.text {
                libc::free(s.cast_mut().cast())
            }
            write(row, HashRow::default())
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_file_hashes(
    rows: *mut HashRow,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The array has count initialized rows and is owned by the caller.
    unsafe {
        for i in 0..count {
            cbm_store_clear_file_hash(rows.add(i as usize))
        }
        libc::free(rows.cast())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_file_hash(
    s: Store,
    project: Text,
    path: Text,
) -> i32 {
    // SAFETY: The caller lends both keys and the store for the write.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        status(s, records::delete(db, param(project), Some(param(path))))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_file_hashes(
    s: Store,
    project: Text,
) -> i32 {
    // SAFETY: The caller lends the key and store for the write.
    unsafe {
        let Some(db) = cached(s) else { return -1 };
        status(s, records::delete(db, param(project), None))
    }
}

impl SurfaceRow {
    unsafe fn input(&self) -> Surface<Param<'_>, Option<&[u8]>> {
        // SAFETY: Non-null strings are terminated and the optional bloom spans len bytes.
        unsafe {
            let [project, path, sha, defs] = self.text;
            let fallback = |p: Text, d: &'static [u8]| {
                if p.is_null() {
                    Param::Text(d)
                } else {
                    param(p)
                }
            };
            let bloom = (!self.bloom.is_null() && self.len > 0).then(|| {
                std::slice::from_raw_parts(self.bloom.cast(), self.len as usize)
            });
            Surface {
                text: [
                    param(project),
                    param(path),
                    fallback(sha, b""),
                    fallback(defs, b"[]"),
                    fallback(self.config, b""),
                ],
                bloom,
            }
        }
    }
    fn copy(row: Surface<CString, Vec<u8>>) -> Option<Self> {
        let mut result = SurfaceRow::default();
        // SAFETY: All source strings are terminated. The bloom allocation is
        // distinct from the source and initialized before transfer.
        unsafe {
            let [a, b, c, d, config] =
                row.text.map(|v| libc::strdup(c_str(&v)).cast_const());
            result.text = [a, b, c, d];
            result.config = config;
            if !row.bloom.is_empty() {
                let p = libc::malloc(row.bloom.len()).cast::<u8>();
                if !p.is_null() {
                    ptr::copy_nonoverlapping(
                        row.bloom.as_ptr(),
                        p,
                        row.bloom.len(),
                    );
                    written(p, row.bloom.len());
                    result.bloom = p.cast();
                    result.len = row.bloom.len() as i32;
                }
            }
            if result.text.iter().any(|p| p.is_null())
                || config.is_null()
                || (!row.bloom.is_empty() && result.bloom.is_null())
            {
                result.clear();
                return None;
            }
        }
        Some(result)
    }
    unsafe fn clear(&self) {
        // SAFETY: All six fields are independent libc allocations or null.
        unsafe {
            for p in self.text {
                libc::free(p.cast_mut().cast())
            }
            libc::free(self.config.cast_mut().cast());
            libc::free(self.bloom.cast_mut())
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_upsert_lsp_surface_batch(
    s: Store,
    rows: *const SurfaceRow,
    count: i32,
) -> i32 {
    if count == 0 {
        return 0;
    }
    if rows.is_null() || count < 0 {
        return -1;
    }
    // SAFETY: The caller retains count rows, their strings and bloom buffers
    // for this synchronous transaction.
    unsafe {
        let Some(db) = connection(s) else { return -1 };
        let rows = std::slice::from_raw_parts(rows, count as usize);
        status(
            s,
            records::batch(
                &db,
                rows.iter(),
                |row| records::save_surface(&db, row.input()),
                |op| store_set_error_sqlite(s, c_str(op)),
            ),
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_get_lsp_surfaces(
    s: Store,
    project: Text,
    out: *mut *mut SurfaceRow,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Both output slots are writable. Transfer only complete rows
    // and release initialized copies on any allocation failure.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        let Some(db) = connection(s) else { return -1 };
        let rows = match records::surfaces(&db, param(project)) {
            Ok(rows) => rows,
            Err(op) => return status(s, Err(op)),
        };
        let n = rows.len();
        let p =
            libc::calloc(n.max(1), size_of::<SurfaceRow>()).cast::<SurfaceRow>();
        if p.is_null() {
            return -1;
        }
        for (i, row) in rows.into_iter().enumerate() {
            let Some(copy) = SurfaceRow::copy(row) else {
                cbm_store_free_lsp_surfaces(p, i as i32);
                return -1;
            };
            write(p.add(i), copy)
        }
        write(out, p);
        write(count, n as i32);
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_delete_lsp_surfaces(
    s: Store,
    project: Text,
) -> i32 {
    // SAFETY: The project and store are borrowed for the deletion.
    unsafe {
        let Some(db) = connection(s) else { return -1 };
        status(s, records::delete_surfaces(&db, param(project)))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_free_lsp_surfaces(
    rows: *mut SurfaceRow,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The caller returns the initialized prefix and its allocation.
    unsafe {
        for i in 0..count {
            (*rows.add(i as usize)).clear()
        }
        libc::free(rows.cast())
    }
}
