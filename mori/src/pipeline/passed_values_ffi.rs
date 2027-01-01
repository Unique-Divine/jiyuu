//! C entry points of [`crate::passed_values`]. The registry owns the table. It
//! changes only while imports are linked, before any call is resolved.

use crate::delta_rows_ffi::{Store, bytes, connection};
use crate::passed_values::{Kind, PassedValues};
use rusqlite::{Connection, params};
use std::ffi::{CStr, CString, c_char, c_void};

unsafe extern "C" {
    fn cbm_pipeline_fqn_symbol_prefix_len(
        project: *const c_char,
        path: *const c_char,
    ) -> usize;
}

/// # Safety
/// `text` has at least `len` bytes that live as long as the result.
unsafe fn part<'a>(text: *const c_char, len: usize) -> &'a [u8] {
    // SAFETY: As above.
    unsafe { std::slice::from_raw_parts(text.cast(), len) }
}

#[unsafe(no_mangle)]
extern "C" fn mori_passed_values_new() -> *mut PassedValues {
    Box::into_raw(Box::default())
}

/// # Safety
/// `table` is null or comes from `mori_passed_values_new`, and is given back.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_passed_values_free(table: *mut PassedValues) {
    if !table.is_null() {
        // SAFETY: The caller gives the table back.
        drop(unsafe { Box::from_raw(table) });
    }
}

/// Starts a file again: without imports, and with what it passes on.
///
/// # Safety
/// The strings are live. `passes_on` can be null.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_passed_values_file(
    table: &mut PassedValues,
    scope: *const c_char,
    scope_len: usize,
    path: *const c_char,
    passes_on: *const c_char,
) {
    // SAFETY: The caller lends the strings for this call.
    unsafe {
        table.file(part(scope, scope_len), bytes(path), bytes(passes_on));
    }
}

/// # Safety
/// The strings are live.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_passed_values_make(
    table: &mut PassedValues,
    variable: *const c_char,
    made_of: *const c_char,
) {
    // SAFETY: The caller lends the strings for this call.
    unsafe { table.make(bytes(variable), bytes(made_of)) };
}

/// # Safety
/// The strings are live and have at least the lengths given.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_passed_values_import(
    table: &mut PassedValues,
    scope: *const c_char,
    scope_len: usize,
    local: *const c_char,
    target: *const c_char,
    target_len: usize,
    path: *const c_char,
) {
    // SAFETY: The caller lends the strings for this call.
    unsafe {
        table.import(
            part(scope, scope_len),
            bytes(local),
            part(target, target_len),
            bytes(path),
        );
    }
}

/// The qualified name of a file, without `index`.
fn scope<'q>(project: &CStr, path: &[u8], qn: &'q [u8]) -> &'q [u8] {
    let len = CString::new(path).map_or(0, |path| {
        // SAFETY: Both are C strings that live during the call.
        unsafe {
            cbm_pipeline_fqn_symbol_prefix_len(project.as_ptr(), path.as_ptr())
        }
    });
    if len == 0 {
        qn
    } else {
        qn.get(..len).unwrap_or(qn)
    }
}

const TEXTS: &str = r#"FROM nodes WHERE project = CAST(?1 AS TEXT)
    AND label IN ('Module','Variable')
    AND (instr(properties, '"passes_on":"') > 0
        OR instr(properties, '"made_of":"') > 0)"#;

/// What the index holds for the files that an update does not read again.
fn seed(
    table: &mut PassedValues,
    db: &Connection,
    project: &CStr,
) -> rusqlite::Result<()> {
    let name = project.to_bytes();
    let mut nodes = db.prepare(&format!(
        "SELECT label = 'Module', qualified_name, file_path, \
         coalesce(json_extract(properties, '$.passes_on'), ''), \
         coalesce(json_extract(properties, '$.made_of'), '') {TEXTS} \
         ORDER BY label"
    ))?;
    let mut rows = nodes.query(params![name])?;
    while let Some(row) = rows.next()? {
        let column = |at| row.get_ref(at)?.as_bytes().map_err(Into::into);
        let text = |at| -> rusqlite::Result<&[u8]> { column(at) };
        let (qn, path) = (text(1)?, text(2)?);
        if row.get(0)? {
            table.file(scope(project, path, qn), path, text(3)?);
        } else {
            table.make(qn, text(4)?);
        }
    }
    let mut edges = db.prepare(&format!(
        "SELECT s.qualified_name, s.file_path, \
         coalesce(json_extract(e.properties, '$.local_name'), ''), \
         t.qualified_name, t.file_path, t.label = 'Folder' \
         FROM edges e JOIN nodes s ON s.id = e.source_id \
         JOIN nodes t ON t.id = e.target_id \
         WHERE e.type = 'IMPORTS' AND s.id IN (SELECT id FROM nodes \
         WHERE project = CAST(?1 AS TEXT) AND label = 'File' \
         AND file_path IN (SELECT file_path {TEXTS})) ORDER BY e.id"
    ))?;
    let mut rows = edges.query(params![name])?;
    while let Some(row) = rows.next()? {
        let text = |at| -> rusqlite::Result<&[u8]> {
            row.get_ref(at)?.as_bytes().map_err(Into::into)
        };
        let (qn, path) = (text(3)?, text(4)?);
        let target = if row.get(5)? {
            qn
        } else {
            scope(project, path, qn)
        };
        let source = scope(project, text(1)?, text(0)?);
        table.import(source, text(2)?, target, path);
    }
    Ok(())
}

/// # Safety
/// C lends the store and the project for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_passed_values_seed(
    table: &mut PassedValues,
    store: Store,
    project: *const c_char,
) -> bool {
    // SAFETY: As above.
    unsafe {
        connection(store)
            .is_some_and(|db| seed(table, &db, CStr::from_ptr(project)).is_ok())
    }
}

/// Writes the name of the function that `name.member()` calls to `out`, if
/// `name` is exported by the file or folder `from`.
///
/// # Safety
/// The strings are live, `out` has `out_len` bytes, and `label_of` gives null
/// or a C string for a name of `registry`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_passed_values_find(
    table: &PassedValues,
    from: *const c_char,
    name: *const c_char,
    member: *const c_char,
    label_of: unsafe extern "C" fn(
        *const c_void,
        *const c_char,
    ) -> *const c_char,
    registry: *const c_void,
    out: *mut c_char,
    out_len: usize,
) -> bool {
    let kind = |qn: &[u8]| {
        let qn = CString::new(qn).ok()?;
        // SAFETY: The registry is live, and its labels are C strings.
        let label = unsafe {
            let label = label_of(registry, qn.as_ptr());
            (!label.is_null()).then(|| bytes(label))?
        };
        match label {
            b"Function" | b"Method" => Some(Kind::Function),
            b"Class" => Some(Kind::Class),
            b"Variable" => Some(Kind::Other),
            _ => None,
        }
    };
    // SAFETY: The caller lends the strings, and `out` has room for the name
    // and its end.
    unsafe {
        match table.function(bytes(from), bytes(name), bytes(member), &kind) {
            Some(found) if found.len() < out_len => {
                out.copy_from_nonoverlapping(found.as_ptr().cast(), found.len());
                out.add(found.len()).write(0);
                true
            }
            _ => false,
        }
    }
}
