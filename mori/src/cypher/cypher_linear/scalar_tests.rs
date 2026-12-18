use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::slice;
use std::time::Instant;

use rusqlite::ffi::sqlite3;

use super::{
    Connection, ENGINE_LIMIT, ExecutionBudget, ExecutionError, ResultRows,
    classify,
};

#[repr(C)]
#[derive(Default)]
pub(crate) struct NativeResult {
    columns: *const *const c_char,
    col_count: c_int,
    rows: *const *const *const c_char,
    row_count: c_int,
    pub(crate) truncated: bool,
    error: *const c_char,
    warning: *const c_char,
}

#[repr(C)]
struct NativeBudget {
    deadline_ms: u64,
    cancelled: unsafe extern "C" fn(*mut c_void) -> bool,
    context: *mut c_void,
}

unsafe extern "C" {
    fn cbm_store_open_memory() -> *mut c_void;
    fn cbm_store_generation_advance(store: *mut c_void) -> c_int;
    fn cbm_store_get_db(store: *mut c_void) -> *mut sqlite3;
    fn cbm_store_dump_to_file(store: *mut c_void, path: *const c_char) -> c_int;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_cypher_execute(
        store: *mut c_void,
        query: *const c_char,
        project: *const c_char,
        max_rows: c_int,
        out: *mut NativeResult,
    ) -> c_int;
    fn cbm_cypher_budget_start(
        cancelled: unsafe extern "C" fn(*mut c_void) -> bool,
        context: *mut c_void,
    ) -> NativeBudget;
    fn cbm_cypher_execute_with_budget(
        store: *mut c_void,
        query: *const c_char,
        project: *const c_char,
        max_rows: c_int,
        out: *mut NativeResult,
        budget: *const NativeBudget,
    ) -> c_int;
    fn cbm_cypher_result_free(out: *mut NativeResult);
}

impl Drop for NativeResult {
    fn drop(&mut self) {
        unsafe { cbm_cypher_result_free(self) }
    }
}

impl NativeResult {
    pub(crate) fn error(&self) -> Option<&[u8]> {
        (!self.error.is_null())
            .then(|| unsafe { CStr::from_ptr(self.error) }.to_bytes())
    }

    pub(crate) fn warning(&self) -> Option<&[u8]> {
        (!self.warning.is_null())
            .then(|| unsafe { CStr::from_ptr(self.warning) }.to_bytes())
    }

    pub(crate) fn columns(&self) -> Vec<&[u8]> {
        unsafe { cells(self.columns, self.col_count) }
    }

    pub(crate) fn rows(&self) -> Vec<Vec<&[u8]>> {
        if self.row_count == 0 {
            return vec![];
        }
        unsafe { slice::from_raw_parts(self.rows, self.row_count as usize) }
            .iter()
            .map(|&row| unsafe { cells(row, self.col_count) })
            .collect()
    }
}

// SAFETY: Every entry in the native result's length-delimited array is a
// NUL-terminated cell owned by the result.
unsafe fn cells<'a>(
    values: *const *const c_char,
    count: c_int,
) -> Vec<&'a [u8]> {
    if count == 0 {
        return vec![];
    }
    unsafe { slice::from_raw_parts(values, count as usize) }
        .iter()
        .map(|&value| unsafe { CStr::from_ptr(value) }.to_bytes())
        .collect()
}

struct NativeStore(*mut c_void);

impl Drop for NativeStore {
    fn drop(&mut self) {
        unsafe { cbm_store_close(self.0) }
    }
}

pub(crate) struct GraphFixture {
    // Drop the borrowed connection before the native store that owns it.
    connection: Connection,
    store: NativeStore,
    project: CString,
}

impl GraphFixture {
    pub(crate) fn new(project: &str) -> Self {
        let store = NativeStore(unsafe { cbm_store_open_memory() });
        assert!(!store.0.is_null());
        // Seed one cursor generation shared by every snapshot of this graph.
        assert_eq!(unsafe { cbm_store_generation_advance(store.0) }, 0);
        let fixture = Self {
            // SAFETY: The store owns this handle and outlives the connection.
            connection: unsafe {
                Connection::from_handle(cbm_store_get_db(store.0))
            }
            .unwrap(),
            store,
            project: CString::new(project).unwrap(),
        };
        fixture
            .db()
            .execute(
                "INSERT INTO projects VALUES (?1, 'now', '/tmp')",
                [project],
            )
            .unwrap();
        fixture
    }

    pub(crate) fn db(&self) -> &Connection {
        &self.connection
    }

    pub(crate) fn dump(&self, path: &std::path::Path) {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: Both the store and the path live through the synchronous backup.
        assert_eq!(
            unsafe { cbm_store_dump_to_file(self.store.0, path.as_ptr()) },
            0
        );
    }

    fn scalar() -> Self {
        let fixture = Self::new("p");
        fixture.db().execute_batch(
            "INSERT INTO nodes(project, label, name, qualified_name, properties) VALUES
                ('p', 'Probe', 'éclair', 'first', '{\"offset\":\" 1suffix\"}'),
                ('p', 'Probe', 'éclat', 'second', '{}'),
                ('p', 'Probe', 'école', 'third', '{}'),
                ('p', 'Binary', CAST(X'FF6120620063' AS TEXT), 'binary', '{}');
             INSERT INTO edges(project, source_id, target_id, type, properties)
                VALUES ('p', 1, 2, 'CALLS',
                        '{\"suffix\":\"air\",\"blank\":\"\",\"json_null\":null,\"prefix\":\"fore\"}');",
        ).unwrap();
        fixture
    }

    pub(crate) fn native(&self, source: &str) -> NativeResult {
        let source = CString::new(source).unwrap();
        let mut result = NativeResult::default();
        let status = unsafe {
            cbm_cypher_execute(
                self.store.0,
                source.as_ptr(),
                self.project.as_ptr(),
                0,
                &mut result,
            )
        };
        assert_eq!(status == 0, result.error().is_none());
        result
    }

    pub(crate) fn rust(
        &self,
        source: &str,
    ) -> Result<ResultRows, ExecutionError> {
        classify(source)
            .unwrap_or_else(|error| panic!("{source}: {error:?}"))
            .execute_on(self.db(), self.project.to_str().unwrap())
    }

    pub(crate) fn compare(&self, source: &str) -> ResultRows {
        let native = self.native(source);
        assert_eq!(native.error(), None, "{source}");
        let rust = self
            .rust(source)
            .unwrap_or_else(|error| panic!("{source}: {error:?}"));
        assert_eq!(rust.rows, native.rows(), "{source}");
        assert_eq!(
            rust.columns
                .iter()
                .map(|name| name.as_bytes())
                .collect::<Vec<_>>(),
            native.columns(),
            "{source}"
        );
        assert_eq!(rust.truncated, native.truncated, "{source}");
        assert_eq!(
            rust.warning().as_deref().map(str::as_bytes),
            native.warning(),
            "{source}"
        );
        rust
    }

    fn assert_rows(&self, source: &str, expected: &[&[&[u8]]]) {
        assert_eq!(self.compare(source).rows, expected, "{source}");
    }
}

#[test]
fn evaluators_share_the_callers_transaction() {
    let graph = GraphFixture::new("client");
    let tx = graph.db().unchecked_transaction().unwrap();
    tx.execute(
        "INSERT INTO nodes(project, label, name, qualified_name)
         VALUES ('client', 'Probe', 'pending', 'first')",
        [],
    )
    .unwrap();
    let source = "MATCH (n:Probe) RETURN n.name AS name";
    graph.assert_rows(source, &[&[b"pending"]]);
    tx.rollback().unwrap();
    graph.assert_rows(source, &[]);
}

#[test]
fn scalar_bytes_arity_and_stable_limit() {
    let fixture = GraphFixture::scalar();
    fixture.assert_rows(
        "MATCH (n:Probe {qn: 'first'}) RETURN \
         LeFt(n.name, n.offset), right(n.name, 4, 'ignored') AS suffix, \
         replace(n.name, 'air', 'at') AS replacement, substring(n.name, 1, 1) AS split, \
         coalesce(n.missing, n.name) AS original",
        &[&[b"\xc3", b"lair", "éclat".as_bytes(), b"\xa9", "éclair".as_bytes()]],
    );
    fixture.assert_rows(
        "MATCH (n:Probe {qn: 'first'}) RETURN replace(n.name, '') AS missing, \
         left(n.name, ' -1') AS negative, coalesce() AS empty",
        &[&[b"", b"", b""]],
    );
    fixture.assert_rows(
        "MATCH (n:Binary) RETURN replace(n.name, 'a', '') AS removed, \
         replace(n.name, '', 'ignored') AS unchanged, \
         right(n.name, '9999999999999999999999999') AS all_bytes, \
         coalesce(n.name, 'fallback') AS original",
        &[&[b"\xff b", b"\xffa b", b"\xffa b", b"\xffa b"]],
    );
    fixture.assert_rows(
        "MATCH (n:Probe) RETURN left(n.name, 2) AS prefix, n.qn AS qn \
         ORDER BY prefix DESC SKIP 1 LIMIT 1",
        &[&["é".as_bytes(), b"second"]],
    );
    fixture.assert_rows(
        "MATCH (a:Probe)-[r:CALLS]->(b) WHERE replace(a.name, r.suffix, 'at') = b.name \
         WITH right(b.name, 2) AS tail WHERE left(tail, 1) = 'a' RETURN tail",
        &[&[b"at"]],
    );
    let long = "abcdef".repeat(200);
    let query = format!(
        "MATCH (n:Binary) RETURN coalesce('{long}') AS full, \
         right('{long}', 700) AS suffix, replace('{long}', 'a', 'AA') AS replacement"
    );
    let expanded = long.replace('a', "AA");
    fixture.assert_rows(
        &query,
        &[&[
            long.as_bytes(),
            &long.as_bytes()[long.len() - 511..],
            &expanded.as_bytes()[..511],
        ]],
    );
}

#[test]
fn scalar_native_fallback_and_parser_offset() {
    let fixture = GraphFixture::scalar();
    let fallback = "MATCH (n:Probe {qn: 'first'}) RETURN \
        CASE WHEN right(n.name, 3) = 'air' THEN 'yes' ELSE 'no' END AS result";
    assert!(classify(fallback).is_err());
    assert_eq!(fixture.native(fallback).rows(), [vec![&b"yes"[..]]]);

    let malformed = "MATCH (n:Probe {name: 'éclair'}) RETURN left(n.name,)";
    assert!(classify(malformed).unwrap_err().diagnostic().is_none());
    let native = fixture.native(malformed);
    let error = format!(
        "expected token type 85, got 67 at pos {}",
        malformed.len() - 1
    );
    assert_eq!(native.error(), Some(error.as_bytes()));
}

#[test]
fn wide_edge_projection_preserves_property_values() {
    let fixture = GraphFixture::scalar();
    for (expression, value) in
        [("r.suffix", &b"air"[..]), ("left(r.suffix, 1)", &b"a"[..])]
    {
        let suffixes = (0..8)
            .map(|index| format!("{expression} AS col{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            "MATCH (a)-[r:CALLS]->(b) RETURN r.absent, r.blank, r.json_null, \
             coalesce(r.prefix) AS prefix, {suffixes}"
        );
        let mut expected: Vec<&[u8]> = vec![b"", b"", b"null", b"fore"];
        expected.extend(std::iter::repeat_n(value, 8));
        fixture.assert_rows(&query, &[&expected]);
    }
}

#[test]
fn native_to_string_preserves_edge_properties_and_long_fields() {
    let fixture = GraphFixture::scalar();
    let suffixes = std::iter::repeat_n("r.suffix", 8)
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        "MATCH (a)-[r:CALLS]->(b) RETURN toString(r.absent), \
         toString(r.prefix), {suffixes}"
    );
    let mut expected: Vec<&[u8]> = vec![b"", b"fore"];
    expected.extend(std::iter::repeat_n(&b"air"[..], 8));
    let row = fixture.native(&query);
    assert_eq!(row.error(), None);
    assert_eq!(row.rows(), [expected]);

    let long = "abcdef".repeat(200);
    fixture
        .connection
        .execute(
            "UPDATE nodes SET name = ?1 WHERE qualified_name = 'first'",
            [&long],
        )
        .unwrap();
    let field =
        fixture.native("MATCH (n:Probe {qn: 'first'}) RETURN toString(n.name)");
    assert_eq!(field.error(), None);
    assert_eq!(field.rows(), [vec![long.as_bytes()]]);
}

#[test]
fn scalar_engine_ceiling_and_cancellation() {
    let fixture = GraphFixture::scalar();
    fixture.connection.execute(
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < ?1)
         INSERT INTO nodes(project, label, name, qualified_name)
         SELECT 'p', 'Many', 'value', 'many-' || x FROM seq",
        [ENGINE_LIMIT as i64],
    ).unwrap();
    let source = "MATCH (n:Many) RETURN right(n.name, 3) AS tail";
    let query = classify(source).unwrap();
    let native = fixture.native(source);
    assert!(native.truncated);
    assert_eq!(
        native.error(),
        Some(
            "result exceeded 100k rows — use narrower filters or add LIMIT"
                .as_bytes()
        )
    );
    assert!(matches!(
        query.execute_on(&fixture.connection, "p"),
        Err(ExecutionError::RowCeiling)
    ));

    unsafe extern "C" fn cancel(context: *mut c_void) -> bool {
        let checks = unsafe { &*context.cast::<Cell<usize>>() };
        checks.set(checks.get() + 1);
        checks.get() >= 4
    }
    let checks = Cell::new(0usize);
    let context = ptr::from_ref(&checks).cast_mut().cast();
    let mut native = NativeResult::default();
    let source = CString::new(source).unwrap();
    unsafe {
        let budget = cbm_cypher_budget_start(cancel, context);
        cbm_cypher_execute_with_budget(
            fixture.store.0,
            source.as_ptr(),
            fixture.project.as_ptr(),
            0,
            &mut native,
            &budget,
        );
    }
    assert_eq!(
        native.error(),
        Some(&b"query_graph cancelled for this request"[..])
    );
    assert_eq!(native.row_count, 0);

    checks.set(0);
    let cancelled = || unsafe { cancel(context) };
    let mut budget = ExecutionBudget::new(&Instant::now, &cancelled);
    assert!(matches!(
        query.execute_with_budget(&fixture.connection, "p", &mut budget),
        Err(ExecutionError::Cancelled)
    ));
}
