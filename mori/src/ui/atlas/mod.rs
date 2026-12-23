//! Graph queries behind the UI: the Modules tree, the symbol bundle, scent,
//! bridges, blast, flows, traces, impact and the repository map. Each
//! producer keeps its `cbm_atlas_*` name for the C callers that remain
//! (the handout page and the C suites), and `http.rs` serves their routes.

mod api;
mod flows;
pub(crate) mod http;
pub(crate) mod json;
mod repository;

use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{self, UnwindSafe};

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, Row, ToSql, ffi};

unsafe extern "C" {
    fn cbm_store_get_db(store: *mut c_void) -> *mut ffi::sqlite3;
    fn cbm_layout_region_for_file(
        store: *mut c_void,
        project: *const c_char,
        file_path: *const c_char,
        name_out: *mut *mut c_char,
    ) -> c_int;
    fn cbm_is_test_file_path(path: *const c_char) -> bool;
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_free(class: c_int, ptr: *mut c_void);
}

/// `CBM_MEM_CLASS_OTHER`, where UI buffers returned to C are charged.
const OTHER: c_int = 0;

/// An open store borrowed from C: the handle for C lookups and a
/// non-owning connection for queries.
pub(super) struct Store<'a> {
    raw: *mut c_void,
    project: &'a CStr,
    db: Connection,
}

impl<'a> Store<'a> {
    /// # Safety
    ///
    /// `raw` must be null or a live `cbm_store_t` that outlives this value.
    unsafe fn new(raw: *mut c_void, project: &'a CStr) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: the caller passes a live store; its handle outlives the
        // non-owning connection, which never closes it.
        let db = unsafe { cbm_store_get_db(raw) };
        if db.is_null() {
            return None;
        }
        let db = unsafe { Connection::from_handle(db) }.ok()?;
        Some(Self { raw, project, db })
    }

    fn project(&self) -> Text<'_> {
        Text(self.project.to_bytes())
    }

    /// The cached region id of a file, or -1.
    fn region(&self, file: &[u8]) -> i32 {
        self.lookup_region(file, false).0
    }

    /// The region id and a copy of its name.
    fn region_named(&self, file: &[u8]) -> (i32, Option<Vec<u8>>) {
        self.lookup_region(file, true)
    }

    fn lookup_region(&self, file: &[u8], named: bool) -> (i32, Option<Vec<u8>>) {
        let Some(file) = c_string(file) else {
            return (-1, None);
        };
        let mut name: *mut c_char = std::ptr::null_mut();
        let out = if named {
            &raw mut name
        } else {
            std::ptr::null_mut()
        };
        // SAFETY: the store, project and file are live C strings, and a
        // returned name is an OTHER copy this function frees.
        unsafe {
            let region = cbm_layout_region_for_file(
                self.raw,
                self.project.as_ptr(),
                file.as_ptr(),
                out,
            );
            let copy = (!name.is_null())
                .then(|| CStr::from_ptr(name).to_bytes().to_vec());
            cbm_free(OTHER, name.cast());
            (region, copy)
        }
    }
}

/// `cbm_is_test_file_path`.
fn is_test_file(path: &[u8]) -> bool {
    // SAFETY: the predicate reads a NUL-terminated path.
    c_string(path)
        .is_some_and(|path| unsafe { cbm_is_test_file_path(path.as_ptr()) })
}

fn c_string(bytes: &[u8]) -> Option<std::ffi::CString> {
    std::ffi::CString::new(bytes).ok()
}

/// Bytes bound as SQLite TEXT, as `sqlite3_bind_text` bound C strings.
#[derive(Clone, Copy)]
pub(super) struct Text<'a>(pub(super) &'a [u8]);

impl ToSql for Text<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.0)))
    }
}

/// `sqlite3_column_text`, cut at a NUL as C read it.
fn text(row: &Row<'_>, column: usize) -> Option<Vec<u8>> {
    let bytes = match row.get_ref(column).ok()? {
        ValueRef::Null => return None,
        ValueRef::Integer(value) => return Some(value.to_string().into_bytes()),
        // shortcut: SQLite renders reals with %!.15g; text columns hold text.
        ValueRef::Real(value) => return Some(value.to_string().into_bytes()),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes,
    };
    Some(
        bytes
            .split(|&byte| byte == 0)
            .next()
            .unwrap_or_default()
            .to_vec(),
    )
}

/// `sqlite3_column_int64`.
fn int(row: &Row<'_>, column: usize) -> i64 {
    match row.get_ref(column) {
        Ok(ValueRef::Integer(value)) => value,
        Ok(ValueRef::Real(value)) => value as i64,
        Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => leading_int(bytes),
        _ => 0,
    }
}

/// `sqlite3_column_double`.
fn real(row: &Row<'_>, column: usize) -> f64 {
    match row.get_ref(column) {
        Ok(ValueRef::Integer(value)) => value as f64,
        Ok(ValueRef::Real(value)) => value,
        Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => {
            // shortcut: only the longest valid prefix of plain decimals.
            let text = String::from_utf8_lossy(bytes);
            let text = text.trim_start();
            (1..=text.len())
                .rev()
                .find_map(|end| text.get(..end)?.parse::<f64>().ok())
                .filter(|value| value.is_finite())
                .unwrap_or(0.0)
        }
        _ => 0.0,
    }
}

fn is_null(row: &Row<'_>, column: usize) -> bool {
    matches!(row.get_ref(column), Ok(ValueRef::Null) | Err(_))
}

/// The integer prefix SQLite reads from text, saturating on overflow.
fn leading_int(bytes: &[u8]) -> i64 {
    let mut rest = bytes.trim_ascii_start();
    let negative = rest.first() == Some(&b'-');
    if let Some(b'-' | b'+') = rest.first() {
        rest = &rest[1..];
    }
    let mut value: i64 = 0;
    for &byte in rest.iter().take_while(|byte| byte.is_ascii_digit()) {
        let digit = i64::from(byte - b'0');
        value = value.saturating_mul(10).saturating_add(if negative {
            -digit
        } else {
            digit
        });
    }
    value
}

/// Run `read` on each row until the statement stops returning rows, as the C
/// `while (sqlite3_step(st) == SQLITE_ROW)` loops did: a step error ends the
/// loop quietly.
fn each_row(
    statement: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
    mut read: impl FnMut(&Row<'_>) -> bool,
) -> bool {
    let Ok(mut rows) = statement.query(params) else {
        return false;
    };
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                if !read(row) {
                    return true;
                }
            }
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

/// A C string the caller frees with `cbm_free(CBM_MEM_CLASS_OTHER, ...)`.
fn into_c(json: Option<Vec<u8>>) -> *mut c_char {
    let Some(json) = json else {
        return std::ptr::null_mut();
    };
    // SAFETY: cbm_alloc returns null or len + 1 writable bytes.
    unsafe {
        let out = cbm_alloc(OTHER, json.len() + 1).cast::<u8>();
        if !out.is_null() {
            std::ptr::copy_nonoverlapping(json.as_ptr(), out, json.len());
            *out.add(json.len()) = 0;
        }
        out.cast()
    }
}

/// Run a producer for C: a panic must not unwind into C, so it returns NULL.
fn export(
    produce: impl FnOnce() -> Option<Vec<u8>> + UnwindSafe,
) -> *mut c_char {
    into_c(panic::catch_unwind(produce).ok().flatten())
}

/// # Safety
///
/// `store` must be null or live, and the strings null or NUL terminated.
pub(super) unsafe fn with_store(
    store: *mut c_void,
    project: *const c_char,
    produce: impl FnOnce(&Store<'_>) -> Option<Vec<u8>> + UnwindSafe,
) -> *mut c_char {
    export(|| {
        // SAFETY: the caller's contract.
        let project = unsafe { c_str(project) }?;
        let store = unsafe { Store::new(store, project) }?;
        produce(&store)
    })
}

/// # Safety
///
/// `ptr` must be null or a NUL-terminated string that outlives `'a`.
unsafe fn c_str<'a>(ptr: *const c_char) -> Option<&'a CStr> {
    // SAFETY: the caller's contract.
    (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr) })
}
