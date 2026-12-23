//! Executes search queries against the caller's live SQLite connection.
//!
//! Rust owns the ranked SQL. The native caller supplies the search options
//! and collects rows on the same connection used for other request reads.
//! Pattern search still uses the native predicates and regex functions.

#[cfg(any(feature = "c-backend", test))]
use std::collections::HashMap;
#[cfg(any(feature = "c-backend", test))]
use std::ffi::c_void;
use std::ffi::{CStr, CString, c_char, c_int};
#[cfg(any(feature = "c-backend", test))]
use std::panic;
use std::ptr;

use rusqlite::ffi::{self, sqlite3, sqlite3_stmt};
#[cfg(any(feature = "c-backend", test))]
use rusqlite::{Connection, ToSql, params_from_iter};

use crate::ffi_output::c_str;
use crate::request::optional;

mod ranked_sql;
#[cfg(any(feature = "c-backend", test))]
#[path = "../search_code.rs"]
mod search_code;

#[cfg(any(feature = "c-backend", test))]
const STORE_OK: c_int = 0;
#[cfg(any(feature = "c-backend", test))]
const STORE_ERR: c_int = -1;

#[cfg(any(feature = "c-backend", test))]
type EmitRow = unsafe extern "C" fn(*mut c_void, *mut sqlite3_stmt);
#[cfg(any(feature = "c-backend", test))]
type ReportError = unsafe extern "C" fn(*mut c_void, *const c_char);
#[cfg(all(feature = "c-backend", not(test)))]
type PatternReader = unsafe extern "C" fn(
    *mut sqlite3,
    *const c_char,
    *const c_char,
    *const *const c_char,
    c_int,
    *mut c_int,
    *mut c_void,
    EmitRow,
    ReportError,
) -> c_int;

pub(crate) struct RankFilters<'a> {
    pub(crate) fts_query: &'a CStr,
    pub(crate) project: &'a CStr,
    pub(crate) file_like: Option<&'a CStr>,
    pub(crate) label: Option<&'a CStr>,
    pub(crate) kind: Option<&'a CStr>,
    pub(crate) namespace: Option<&'a CStr>,
    pub(crate) label_weight: f64,
}

pub(crate) struct RankRequest<'a> {
    pub(crate) filters: RankFilters<'a>,
    pub(crate) exact_query: &'a CStr,
    pub(crate) limit: c_int,
    pub(crate) offset: c_int,
    pub(crate) candidate_limit: c_int,
}

pub(crate) struct RankedRow {
    #[cfg(test)]
    id: i64,
    label: CString,
    qualified_name: CString,
    file: CString,
    start_line: c_int,
    end_line: c_int,
    pub(crate) rank: f64,
}

impl RankedRow {
    /// Qualified name, label and file.
    pub(crate) fn texts(&self) -> [&CStr; 3] {
        [&self.qualified_name, &self.label, &self.file]
    }

    pub(crate) fn lines(&self) -> CString {
        crate::graph_queries::lines(self.start_line, self.end_line)
    }
}

pub(crate) struct RankedPage {
    pub(crate) rows: Vec<RankedRow>,
    pub(crate) total: c_int,
    /// The window cut the matches, so the total is a lower bound.
    pub(crate) saturated: bool,
}

#[cfg(all(feature = "c-backend", not(test)))]
type CodeDegreeReader = unsafe extern "C" fn(
    *mut sqlite3,
    *const i64,
    c_int,
    *mut c_int,
    *mut c_int,
) -> bool;

#[cfg(any(feature = "c-backend", test))]
fn count_call_degrees(
    connection: &Connection,
    ids: &[i64],
    inbound: &mut [c_int],
    outbound: &mut [c_int],
) -> rusqlite::Result<()> {
    let mut positions = HashMap::new();
    for (index, &id) in ids.iter().enumerate() {
        // Match the native reader if an ID occurs twice.
        positions.entry(id).or_insert(index);
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let edge_type = "CALLS";
    for (column, counts) in [("target_id", inbound), ("source_id", outbound)] {
        let sql = format!(
            "SELECT {column}, COUNT(*) FROM edges \
             WHERE {column} IN ({placeholders}) AND type = ? GROUP BY {column}"
        );
        let parameters = ids
            .iter()
            .map(|id| id as &dyn ToSql)
            .chain(std::iter::once(&edge_type as &dyn ToSql));
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(parameters))?;
        while let Some(row) = rows.next()? {
            let node_id = row.get::<_, i64>(0)?;
            if let Some(&index) = positions.get(&node_id) {
                // sqlite3_column_int returns the low 32 bits of the count.
                counts[index] = row.get::<_, i64>(1)? as c_int;
            }
        }
    }
    Ok(())
}

#[cfg(any(feature = "c-backend", test))]
unsafe extern "C" fn read_code_degrees(
    db: *mut sqlite3,
    ids: *const i64,
    count: c_int,
    inbound: *mut c_int,
    outbound: *mut c_int,
) -> bool {
    let Ok(count) = usize::try_from(count) else {
        return false;
    };
    if count == 0
        || db.is_null()
        || ids.is_null()
        || inbound.is_null()
        || outbound.is_null()
    {
        return false;
    }
    panic::catch_unwind(|| {
        // SAFETY: C lends a live connection, initialized IDs and separate
        // writable output buffers. from_handle does not close the connection.
        unsafe {
            let connection = Connection::from_handle(db)?;
            let ids = std::slice::from_raw_parts(ids, count);
            inbound.write_bytes(0, count);
            outbound.write_bytes(0, count);
            count_call_degrees(
                &connection,
                ids,
                std::slice::from_raw_parts_mut(inbound, count),
                std::slice::from_raw_parts_mut(outbound, count),
            )
        }
    })
    .is_ok_and(|result| result.is_ok())
}

struct Statement(*mut sqlite3_stmt);

impl Statement {
    // The caller lends the DB for the lifetime of the statement and supplies
    // NUL-terminated SQL.
    #[cfg(any(feature = "c-backend", test))]
    unsafe fn prepare(db: *mut sqlite3, sql: *const c_char) -> Option<Self> {
        // SAFETY: The arguments follow the contract above.
        unsafe { Self::prepare_with_len(db, sql, -1) }
    }

    unsafe fn prepare_rank_sql(db: *mut sqlite3, sql: &str) -> Option<Self> {
        let len = c_int::try_from(sql.len()).ok()?;
        // SAFETY: SQLite borrows exactly len bytes from SQL during prepare.
        unsafe { Self::prepare_with_len(db, sql.as_ptr().cast(), len) }
    }

    unsafe fn prepare_with_len(
        db: *mut sqlite3,
        sql: *const c_char,
        len: c_int,
    ) -> Option<Self> {
        let mut stmt = ptr::null_mut();
        // SAFETY: The caller lends the connection and SQL for prepare.
        let status = unsafe {
            ffi::sqlite3_prepare_v2(db, sql, len, &mut stmt, ptr::null_mut())
        };
        (status == ffi::SQLITE_OK && !stmt.is_null()).then(|| Self(stmt))
    }

    // The caller lends a NUL-terminated string, or NULL for a SQL NULL.
    unsafe fn bind_text(&self, index: c_int, value: *const c_char) -> c_int {
        // SAFETY: SQLite copies the native plan's string before returning.
        unsafe {
            ffi::sqlite3_bind_text(
                self.0,
                index,
                value,
                -1,
                ffi::SQLITE_TRANSIENT(),
            )
        }
    }

    #[cfg(any(feature = "c-backend", test))]
    unsafe fn bind_texts(&self, binds: &[*const c_char]) {
        for (index, value) in binds.iter().enumerate() {
            // SAFETY: The native plan lends its bound values for the query.
            unsafe { self.bind_text(index as c_int + 1, *value) };
        }
    }

    fn bind_int(&self, index: c_int, value: c_int) {
        // SAFETY: Self owns a live SQLite statement.
        unsafe { ffi::sqlite3_bind_int(self.0, index, value) };
    }

    fn step(&self) -> c_int {
        // SAFETY: Self owns a live SQLite statement.
        unsafe { ffi::sqlite3_step(self.0) }
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        // SAFETY: Statement finalization belongs exclusively to Self.
        unsafe { ffi::sqlite3_finalize(self.0) };
    }
}

#[cfg(any(feature = "c-backend", test))]
unsafe extern "C" fn read_pattern(
    db: *mut sqlite3,
    count_sql: *const c_char,
    page_sql: *const c_char,
    binds: *const *const c_char,
    bind_count: c_int,
    total: *mut c_int,
    context: *mut c_void,
    emit: EmitRow,
    report: ReportError,
) -> c_int {
    let result = panic::catch_unwind(|| {
        // SAFETY: The C caller lends the connection, binds, and callbacks
        // for this invocation. Statement handles never outlive the call.
        unsafe {
            let binds = std::slice::from_raw_parts(binds, bind_count as usize);
            if let Some(count) = Statement::prepare(db, count_sql) {
                count.bind_texts(binds);
                if count.step() == ffi::SQLITE_ROW {
                    *total = ffi::sqlite3_column_int(count.0, 0);
                }
            }
            let Some(page) = Statement::prepare(db, page_sql) else {
                report(context, c"search prepare".as_ptr());
                return STORE_ERR;
            };
            page.bind_texts(binds);
            loop {
                match page.step() {
                    ffi::SQLITE_DONE => return STORE_OK,
                    ffi::SQLITE_ROW => emit(context, page.0),
                    _ => {
                        report(context, c"row scan aborted".as_ptr());
                        return STORE_ERR;
                    }
                }
            }
        }
    });
    result.unwrap_or_else(|_| {
        // SAFETY: The only caller provides a valid error callback and context.
        unsafe { report(context, c"Rust search reader failed".as_ptr()) };
        STORE_ERR
    })
}

// Parameter positions shared by the BM25 statements.
const QUERY: c_int = 1;
const PROJECT: c_int = 2;
const LIMIT: c_int = 3;
const OFFSET: c_int = 4;
const WINDOW: c_int = 5;
const FILE: c_int = 6;
const LABEL: c_int = 7;
const EXACT: c_int = 8;
const KIND: c_int = 9;
const NAMESPACE: c_int = 10;
const LABEL_WEIGHT: c_int = 11;
const ALL_CANDIDATES: c_int = -1;
const PAGE_TOTAL_COLUMN: c_int = 8;

fn present(value: Option<&CStr>) -> Option<&CStr> {
    value.filter(|text| !text.is_empty())
}

impl RankFilters<'_> {
    fn bind(&self, stmt: &Statement) {
        for (index, value) in [
            (QUERY, Some(self.fts_query)),
            (PROJECT, Some(self.project)),
            (FILE, present(self.file_like)),
            (LABEL, present(self.label)),
            (KIND, present(self.kind)),
            (NAMESPACE, present(self.namespace)),
        ] {
            // SAFETY: SQLite copies the terminated string, or binds NULL.
            unsafe {
                stmt.bind_text(index, value.map_or(ptr::null(), c_str));
            }
        }
    }
}

unsafe fn count_all_candidates(
    db: *mut sqlite3,
    filters: &RankFilters<'_>,
) -> c_int {
    // SAFETY: The caller lends the connection.
    unsafe {
        let Some(count) = Statement::prepare_rank_sql(db, ranked_sql::COUNT)
        else {
            return 0;
        };
        filters.bind(&count);
        if count.step() == ffi::SQLITE_ROW {
            ffi::sqlite3_column_int(count.0, 0)
        } else {
            0
        }
    }
}

impl Statement {
    /// A text column of the current row, cut at a NUL as C reads it.
    fn text(&self, column: c_int) -> CString {
        // SAFETY: SQLite terminates the text and keeps it until the next step.
        unsafe {
            optional(ffi::sqlite3_column_text(self.0, column).cast())
                .unwrap_or_default()
                .to_owned()
        }
    }

    fn ranked_row(&self) -> RankedRow {
        // SAFETY: Self owns a live statement, which has a current row.
        let int = |column| unsafe { ffi::sqlite3_column_int(self.0, column) };
        RankedRow {
            #[cfg(test)]
            // SAFETY: As above.
            id: unsafe { ffi::sqlite3_column_int64(self.0, 0) },
            label: self.text(1),
            qualified_name: self.text(3),
            file: self.text(4),
            start_line: int(5),
            end_line: int(6),
            // SAFETY: As above.
            rank: unsafe { ffi::sqlite3_column_double(self.0, 7) },
        }
    }
}

/// The first column of the first row, empty without a row. `None` when the
/// statement does not compile.
///
/// # Safety
/// `db` is a live connection.
pub(crate) unsafe fn first_text(
    db: *mut sqlite3,
    sql: &str,
    binds: [&CStr; 2],
) -> Option<Vec<u8>> {
    // SAFETY: The caller lends the connection, and SQLite copies the binds.
    let statement = unsafe { Statement::prepare_rank_sql(db, sql) }?;
    for (index, value) in (1..).zip(binds) {
        // SAFETY: As above.
        unsafe { statement.bind_text(index, c_str(value)) };
    }
    let found = statement.step() == ffi::SQLITE_ROW;
    let text = found.then(|| statement.text(0)).unwrap_or_default();
    Some(text.into_bytes())
}

/// Rank the full-text matches. `None` when the index has no full-text table.
///
/// # Safety
/// `db` is a live connection.
pub(crate) unsafe fn rank(
    db: *mut sqlite3,
    request: &RankRequest<'_>,
) -> Option<RankedPage> {
    let filters = &request.filters;
    // SAFETY: The caller lends the connection. SQLite copies each bound
    // string, and the statements are finalized before returning.
    unsafe {
        let saturated = Statement::prepare_rank_sql(db, ranked_sql::PROBE)
            .is_none_or(|probe| {
                probe.bind_text(QUERY, c_str(filters.fts_query));
                probe.bind_int(2, request.candidate_limit);
                probe.step() != ffi::SQLITE_DONE
            });
        let has_post_filter = filters.file_like.is_some()
            || present(filters.kind).is_some()
            || present(filters.namespace).is_some();
        let mut window = if saturated && has_post_filter {
            ALL_CANDIDATES
        } else {
            request.candidate_limit
        };
        let (ranked, first_row, total) = loop {
            let sql = if window == ALL_CANDIDATES {
                ranked_sql::PAGE
            } else {
                ranked_sql::PAGE_WITH_COUNT
            };
            // Older or lean databases can lack the FTS table.
            let ranked = Statement::prepare_rank_sql(db, sql)?;
            filters.bind(&ranked);
            ranked.bind_int(LIMIT, request.limit);
            ranked.bind_int(OFFSET, request.offset);
            ranked.bind_text(EXACT, c_str(request.exact_query));
            ffi::sqlite3_bind_double(
                ranked.0,
                LABEL_WEIGHT,
                filters.label_weight,
            );

            if window == ALL_CANDIDATES {
                // Do not materialize the potentially unbounded fallback.
                let total = count_all_candidates(db, filters);
                let first_row = ranked.step();
                break (ranked, first_row, total);
            }
            ranked.bind_int(WINDOW, window);
            let first_row = ranked.step();
            let total = if first_row == ffi::SQLITE_ROW {
                ffi::sqlite3_column_int(ranked.0, PAGE_TOTAL_COLUMN)
            } else {
                0
            };
            if !saturated || total != 0 {
                break (ranked, first_row, total);
            }
            window = ALL_CANDIDATES;
        };

        let mut rows = Vec::new();
        for index in 0..request.limit {
            let status = if index == 0 { first_row } else { ranked.step() };
            if status != ffi::SQLITE_ROW
                || ffi::sqlite3_column_type(ranked.0, 0) == ffi::SQLITE_NULL
            {
                break;
            }
            rows.push(ranked.ranked_row());
        }
        Some(RankedPage {
            rows,
            total,
            saturated: saturated && window != ALL_CANDIDATES,
        })
    }
}

#[cfg(all(feature = "c-backend", not(test)))]
unsafe extern "C" {
    fn cbm_store_set_pattern_search_reader(reader: PatternReader);
    fn cbm_mcp_set_search_code_degrees_reader(reader: CodeDegreeReader);
}

#[cfg(all(feature = "c-backend", not(test)))]
/// Register the search readers used by the linked binary.
///
/// # Safety
/// Must be called before native worker threads start.
pub unsafe fn register_search_readers() {
    // SAFETY: The registered function lives for the process lifetime.
    unsafe {
        cbm_store_set_pattern_search_reader(read_pattern);
        cbm_mcp_set_search_code_degrees_reader(read_code_degrees);
        search_code::register();
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;

    #[test]
    fn search_code_counts_calls_in_input_order_and_keeps_zero_degrees() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE edges(source_id INTEGER, target_id INTEGER, type TEXT);
                 INSERT INTO edges VALUES (1,2,'CALLS'), (1,3,'CALLS'),
                 (2,1,'CALLS'), (1,2,'USAGE'), (4,2,'CALLS');",
            )
            .unwrap();
        let ids = [2_i64, 1, 2, 5];
        let mut inbound = [-1; 4];
        let mut outbound = [-1; 4];
        // SAFETY: All buffers and the borrowed handle live through the call.
        let handled = unsafe {
            read_code_degrees(
                connection.handle(),
                ids.as_ptr(),
                4,
                inbound.as_mut_ptr(),
                outbound.as_mut_ptr(),
            )
        };
        assert!(handled);
        assert_eq!(inbound, [2, 1, 0, 0]);
        assert_eq!(outbound, [1, 2, 0, 0]);
    }

    #[derive(Default)]
    struct ResultRows {
        ids: Vec<i64>,
        error: String,
    }

    unsafe extern "C" fn capture(context: *mut c_void, row: *mut sqlite3_stmt) {
        // SAFETY: Each test passes an exclusive ResultRows pointer, and the
        // reader lends one current row for this invocation.
        unsafe {
            let output = &mut *context.cast::<ResultRows>();
            output.ids.push(ffi::sqlite3_column_int64(row, 0));
        }
    }

    unsafe extern "C" fn error(context: *mut c_void, operation: *const c_char) {
        // SAFETY: Each test passes an exclusive ResultRows pointer. The
        // operation is a NUL-terminated diagnostic from read_pattern.
        unsafe {
            let output = &mut *context.cast::<ResultRows>();
            output.error =
                CStr::from_ptr(operation).to_string_lossy().into_owned();
        }
    }

    #[test]
    fn pattern_reader_counts_and_pages_on_the_borrowed_handle() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes (id INTEGER, name TEXT);
             INSERT INTO nodes VALUES (3,'a'), (2,'a'), (4,'b'), (1,'a');",
        )
        .unwrap();
        let bind = [c"a".as_ptr()];
        let mut total = 0;
        let mut output = ResultRows::default();
        // SAFETY: The connection, plan, and outputs stay live until return.
        let status = unsafe {
            read_pattern(
                db.handle(),
                c"SELECT count(*) FROM nodes WHERE name=?1".as_ptr(),
                c"SELECT id FROM nodes WHERE name=?1 ORDER BY name,id LIMIT 1 OFFSET 1".as_ptr(),
                bind.as_ptr(),
                1,
                &mut total,
                ptr::from_mut(&mut output).cast(),
                capture,
                error,
            )
        };
        assert_eq!(status, STORE_OK);
        assert_eq!(total, 3);
        assert_eq!(output.ids, [2]);
        assert!(output.error.is_empty());
    }

    fn ids(page: &RankedPage) -> Vec<i64> {
        page.rows.iter().map(|row| row.id).collect()
    }

    #[test]
    fn ranked_reader_reports_a_window_and_expands_it_for_file_filters() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes (
                id INTEGER PRIMARY KEY, label TEXT, name TEXT, project TEXT,
                qualified_name TEXT, file_path TEXT, start_line INT, end_line INT, properties TEXT
             );
             CREATE VIRTUAL TABLE nodes_fts USING fts5(
                name, qualified_name, label, file_path, body, content=''
             );
             INSERT INTO nodes VALUES
                 (4,'Function','needle','test','test.a.needle','a',1,2,'{}'),
                 (2,'Function','needle','test','test.b.needle','b',1,2,'{}'),
                 (1,'Function','needle','test','test.c.needle','c',1,2,'{}'),
                 (3,'File','needle','test','test.z.needle','z',1,2,'{}');
             INSERT INTO nodes_fts(rowid,name,qualified_name,label,file_path)
                 SELECT id,name,qualified_name,label,file_path FROM nodes;",
        )
        .unwrap();
        let mut request = RankRequest {
            filters: RankFilters {
                fts_query: c"needle",
                project: c"test",
                file_like: None,
                label: None,
                kind: None,
                namespace: None,
                label_weight: 1.0,
            },
            exact_query: c"needle",
            limit: 5,
            offset: 0,
            candidate_limit: 2,
        };
        for (
            path,
            label,
            offset,
            expected_ids,
            expected_total,
            expected_window,
        ) in [
            (None, None, 0, &[4, 2][..], 2, true),
            (None, None, 2, &[][..], 2, true),
            (Some(c"c"), None, 0, &[1][..], 1, false),
            (Some(c"c"), None, 1, &[][..], 1, false),
            (Some(c"%"), None, 1, &[2, 1][..], 3, false),
            (None, Some(c"File"), 0, &[3][..], 1, false),
        ] {
            request.filters.file_like = path;
            request.filters.label = label;
            request.offset = offset;
            // SAFETY: The connection stays open.
            let page = unsafe { rank(db.handle(), &request) }.unwrap();
            assert_eq!(ids(&page), expected_ids);
            assert_eq!(page.total, expected_total);
            assert_eq!(page.saturated, expected_window);
        }
    }
    #[test]
    fn ranked_reader_boosts_names_and_labels_and_pages_by_qualified_name() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes (
                id INTEGER PRIMARY KEY, label TEXT, name TEXT, project TEXT,
                qualified_name TEXT, file_path TEXT, start_line INT, end_line INT, properties TEXT
             );
             CREATE VIRTUAL TABLE nodes_fts USING fts5(
                name, qualified_name, label, file_path
             );
             INSERT INTO nodes VALUES
                 (60,'Function','needle','test','test.a.needle','a',1,2,'{}'),
                 (21,'Method','needle','test','test.b.needle','a',1,2,'{}'),
                 (45,'Function','needle','test','test.z.needle','a',1,2,'{}'),
                 (1,'Route','needle','test','test.01.needle','a',1,2,'{}'),
                 (2,'Class','needle','test','test.02.needle','a',1,2,'{}'),
                 (3,'Table','needle','test','test.03.needle','a',1,2,'{}'),
                 (4,'Module','needle','test','test.04.needle','a',1,2,'{}'),
                 (5,'Method','Needle','test','test.05.needle','a',1,2,'{}'),
                 (7,'Module','Needle','test','test.07.needle','a',1,2,'{}'),
                 (8,'Function','needle_suffix','test','test.08.needle','a',1,2,'{}'),
                 (9,'File','needle','test','test.09.needle','a',1,2,'{}'),
                 (10,'Folder','needle','test','test.10.needle','a',1,2,'{}'),
                 (11,'Variable','needle','test','test.11.needle','a',1,2,'{}'),
                 (12,'Project','needle','test','test.12.needle','a',1,2,'{}');
             INSERT INTO nodes_fts(rowid,name,qualified_name,label,file_path)
                 SELECT id,'needle',qualified_name,label,file_path FROM nodes;",
        )
        .unwrap();
        // Give every row the same lexical score to test boosts and qualified names.
        let mut request = RankRequest {
            filters: RankFilters {
                fts_query: c"needle",
                project: c"test",
                file_like: None,
                label: None,
                kind: None,
                namespace: None,
                label_weight: 1.0,
            },
            exact_query: c"needle",
            limit: 0,
            offset: 0,
            candidate_limit: 20,
        };
        for (offset, limit, label, expected_total, expected_ids) in [
            (0, 2, None, 10, &[60, 21][..]),
            (2, 2, None, 10, &[45, 1][..]),
            (4, 10, None, 10, &[2, 3, 4, 5, 7, 8][..]),
            (0, 10, Some(c"File"), 1, &[9][..]),
        ] {
            request.filters.label = label;
            request.offset = offset;
            request.limit = limit;
            // SAFETY: The connection stays open.
            let page = unsafe { rank(db.handle(), &request) }.unwrap();
            assert_eq!(ids(&page), expected_ids);
            assert_eq!(page.total, expected_total);
            assert!(!page.saturated);
        }
    }
}
