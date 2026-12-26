//! Tool query_graph: one Cypher query, shown a page at a time.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::RwLock;
use std::{ptr, slice};

use rusqlite::ffi::sqlite3;

use super::cursor::{Hash, Snapshot, result_digest};
use super::native::{database, log_debug};
use super::output::{Fields, Json, Tree};
use super::{MAX_VISIBLE_ROWS, fits, is_json, output_budget, relation, reply};
use crate::ffi_output::{self, c_str};
use crate::request::{Arguments, Reply, Request, Store, optional};

const DEFAULT_ROWS: c_int = 200;
/// Rows past the size estimate that the exact search still tries.
const EXACT_HEADROOM: usize = 32;
/// The most rows and bytes to render in full before estimating.
const FULL_PROBE_ROWS: usize = 512;
const FULL_PROBE_BYTES: usize = 16 * 1024 * 1024;

const NO_GENERATION: &CStr = c"index_metadata_error: generation metadata is \
unreadable; reindex before querying";
const CURSOR_AND_OFFSET: &CStr =
    c"invalid_params: cursor cannot be combined with a nonzero offset";
const NO_CURSORS: &CStr = c"cursor_unsupported: this index predates generation \
tracking; reindex before using snapshot pagination";
const RESULT_CHANGED: &CStr = c"stale_cursor: the complete query \
materialization changed since this cursor was issued; re-run the original \
query without 'cursor'";
// The texts of cypher.h.
const DEADLINE_ERROR: &CStr = c"query exceeded the execution time limit — \
narrow the pattern with a WHERE filter, use a directed MATCH instead of an \
unbounded OPTIONAL MATCH, or add LIMIT";
const ROW_CEILING_ERROR: &CStr =
    c"result exceeded 100k rows — use narrower filters or add LIMIT";
const CANCELLED_ERROR: &CStr = c"query_graph cancelled for this request";
const FAILED: &CStr = c"query execution failed";

pub(super) fn handle(request: &Request<'_>) -> Reply {
    match run(request) {
        Ok(payload) => reply(payload),
        Err(reply) => reply,
    }
}

fn run(request: &Request<'_>) -> Result<Option<CString>, Reply> {
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let project = request.project();
    let missed = arguments.string("graph").as_deref() == Some(c"missed");
    let query = arguments
        .string("query")
        .ok_or_else(|| Reply::error(c"query is required"))?;
    if missed && project.is_none() {
        let error = c"project is required when graph=\"missed\"";
        return Err(Reply::error(error));
    }
    let store = request.read_store(project.as_deref())?;
    let project = project.expect("a store has a project");
    let error = |text: &CStr| Reply::error(text);

    let generation = generation(&store).ok_or_else(|| error(NO_GENERATION))?;
    let snapshot = Snapshot::new(&generation, &project, &query, missed);
    let token = arguments.string("cursor");
    let mut offset = arguments.int("offset", 0);
    let cursor = match &token {
        None => None,
        Some(_) if offset != 0 => return Err(error(CURSOR_AND_OFFSET)),
        Some(_) if !snapshot.has_cursors() => return Err(error(NO_CURSORS)),
        Some(token) => Some(snapshot.decode(token).map_err(error)?),
    };
    if let Some(cursor) = &cursor {
        offset = cursor.offset as c_int;
    }

    let graph = if missed {
        shadow_project(&project)
    } else {
        project
    };
    // The row limit is for the page only. Applied to the query, it would
    // change ORDER BY, DISTINCT and aggregates.
    let table = evaluate(request, &store, &query, &graph)
        .map_err(|text| error(&text))?;
    let digest = table.digest();
    if cursor.is_some_and(|cursor| cursor.result != digest.as_bytes()) {
        return Err(error(RESULT_CHANGED));
    }

    let offset = offset.max(0) as usize;
    let limit = match arguments.int("max_rows", DEFAULT_ROWS) {
        0 => MAX_VISIBLE_ROWS,
        limit => limit.clamp(1, MAX_VISIBLE_ROWS),
    };
    let page = Page {
        table: &table,
        offset,
        visible: table.rows.saturating_sub(offset).min(limit as usize),
        snapshot: &snapshot,
        digest: &digest,
    };
    let budget = output_budget(&arguments);
    let (rows, payload) = if is_json(&arguments) {
        page.json_in_budget(budget)
    } else {
        page.tree_in_budget(budget)
    };
    if rows == 0 && !fits(&payload, budget) {
        return Ok(page.floor(is_json(&arguments)));
    }
    Ok(payload)
}

fn generation(store: &Store<'_>) -> Option<CString> {
    let mut buffer = [0_u8; 96];
    ffi_output::bytes(&buffer);
    // SAFETY: C writes a terminated string within the buffer.
    let status = unsafe {
        cbm_store_generation(
            store.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    let text = CStr::from_bytes_until_nul(&buffer).ok()?;
    (status == 0).then(|| text.to_owned())
}

/// The project that holds the files which the index missed.
fn shadow_project(project: &CStr) -> CString {
    let mut buffer = [0_u8; 512];
    ffi_output::bytes(&buffer);
    // SAFETY: C writes a terminated string within the buffer.
    unsafe {
        cbm_store_coverage_shadow_project(
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            c_str(project),
        );
    }
    CStr::from_bytes_until_nul(&buffer)
        .expect("C terminates the name")
        .to_owned()
}

/// Mirrors cbm_cypher_result_t.
#[repr(C)]
struct NativeResult {
    columns: *const *const c_char,
    column_count: c_int,
    rows: *const *const *const c_char,
    row_count: c_int,
    truncated: bool,
    error: *const c_char,
    warning: *const c_char,
}

impl Drop for NativeResult {
    fn drop(&mut self) {
        // SAFETY: C filled the result, or it is empty.
        unsafe { cbm_cypher_result_free(ffi_output::lend_mut(self)) };
    }
}

/// Mirrors cbm_cypher_budget_t.
#[repr(C)]
struct Budget {
    deadline_ms: u64,
    cancelled: unsafe extern "C" fn(*mut c_void) -> bool,
    context: *mut c_void,
}

/// Mirrors cbm_mcp_cypher_cell_t.
#[repr(C)]
#[derive(Clone, Copy)]
struct Cell {
    data: *const u8,
    len: usize,
}

/// Mirrors cbm_mcp_cypher_sink_t.
#[repr(C)]
struct Sink {
    context: *mut c_void,
    begin: unsafe extern "C" fn(
        *mut c_void,
        *const Cell,
        usize,
        usize,
        bool,
        Cell,
    ) -> bool,
    row: unsafe extern "C" fn(*mut c_void, *const Cell) -> bool,
    storage_error: unsafe extern "C" fn(*mut c_void, Cell),
}

type Evaluate = unsafe extern "C" fn(
    *mut sqlite3,
    *const c_char,
    *const c_char,
    unsafe extern "C" fn(*mut c_void) -> c_int,
    *mut c_void,
    *const Sink,
) -> c_int;

// Keep in sync with the graph query ABI assertions in tests/test_mcp.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<NativeResult>() == 48);
    assert!(offset_of!(NativeResult, truncated) == 28);
    assert!(offset_of!(NativeResult, error) == 32);
    assert!(size_of::<Budget>() == 24);
    assert!(size_of::<Cell>() == 16);
    assert!(size_of::<Sink>() == 32);
};

/// Statuses of the registered evaluator, from mcp.h.
const EVALUATED: c_int = 0;
const UNSUPPORTED: c_int = 1;
const DEADLINE: c_int = 2;
const CANCELLED: c_int = 3;
const ROW_CEILING: c_int = 4;

static EVALUATOR: RwLock<Option<Evaluate>> = RwLock::new(None);

/// Register the evaluator that query_graph tries before the C one.
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_set_cypher_evaluator(evaluate: Option<Evaluate>) {
    *EVALUATOR.write().unwrap_or_else(|lock| lock.into_inner()) = evaluate;
}

/// Read the budget with the statuses of the evaluator.
unsafe extern "C" fn budget_status(budget: *mut c_void) -> c_int {
    // SAFETY: `evaluate` passes its live budget.
    match unsafe { cbm_cypher_budget_status(budget.cast()) } {
        1 => DEADLINE,
        2 => CANCELLED,
        _ => EVALUATED,
    }
}

/// The complete result of a query. A NULL cell has no value.
struct Table {
    columns: Vec<*const c_char>,
    /// Row by row.
    cells: Vec<*const c_char>,
    rows: usize,
    truncated: bool,
    warning: Option<CString>,
    _owner: Owner,
}

/// Keeps the strings alive that the cells point to.
enum Owner {
    Rust(#[allow(dead_code)] Vec<Box<[u8]>>),
    Native(#[allow(dead_code)] NativeResult),
}

#[derive(Default)]
struct Collected {
    texts: Vec<Box<[u8]>>,
    columns: Vec<*const c_char>,
    cells: Vec<*const c_char>,
    rows: usize,
    truncated: bool,
    warning: Option<CString>,
    error: Option<CString>,
}

impl Collected {
    /// # Safety
    /// `cells` holds `count` live cells.
    unsafe fn copy(
        &mut self,
        cells: *const Cell,
        count: usize,
    ) -> Vec<*const c_char> {
        (0..count)
            .map(|index| {
                // SAFETY: The caller supplies this many cells.
                let text = unsafe { terminated(*cells.add(index)) };
                let address = text.as_ptr().cast();
                self.texts.push(text);
                address
            })
            .collect()
    }
}

/// # Safety
/// `cell` lends `len` live bytes.
unsafe fn terminated(cell: Cell) -> Box<[u8]> {
    let mut text = Vec::with_capacity(cell.len + 1);
    if cell.len > 0 {
        // SAFETY: The caller supplies the bytes.
        text.extend(unsafe { slice::from_raw_parts(cell.data, cell.len) });
    }
    text.push(0);
    ffi_output::bytes(&text);
    text.into()
}

/// # Safety
/// `cell` lends `len` live bytes.
unsafe fn text(cell: Cell) -> CString {
    // SAFETY: As above.
    let text = unsafe { terminated(cell) };
    CStr::from_bytes_until_nul(&text)
        .expect("terminated")
        .to_owned()
}

unsafe extern "C" fn collect_header(
    context: *mut c_void,
    columns: *const Cell,
    count: usize,
    _rows: usize,
    truncated: bool,
    warning: Cell,
) -> bool {
    // SAFETY: `evaluate` passes its `Collected`, and the evaluator lends the
    // cells for this call.
    unsafe {
        let out = &mut *context.cast::<Collected>();
        out.columns = out.copy(columns, count);
        out.truncated = truncated;
        out.warning = (warning.len > 0).then(|| text(warning));
    }
    true
}

unsafe extern "C" fn collect_row(
    context: *mut c_void,
    cells: *const Cell,
) -> bool {
    // SAFETY: As in `collect_header`. A row has a cell for each column.
    unsafe {
        let out = &mut *context.cast::<Collected>();
        let row = out.copy(cells, out.columns.len());
        out.cells.extend(row);
        out.rows += 1;
    }
    true
}

unsafe extern "C" fn collect_error(context: *mut c_void, detail: Cell) {
    // SAFETY: As in `collect_header`.
    unsafe { (*context.cast::<Collected>()).error = Some(text(detail)) };
}

/// Evaluate on the connection that the generation came from. The registered
/// evaluator goes first; `MORI_IMPL_QUERY=c` skips it. Both share one budget.
fn evaluate(
    request: &Request<'_>,
    store: &Store<'_>,
    query: &CStr,
    project: &CStr,
) -> Result<Table, CString> {
    // SAFETY: The server outlives the budget.
    let mut budget = unsafe {
        cbm_cypher_budget_start(cbm_mcp_read_request_cancelled, request.server())
    };
    // SAFETY: C returns a terminated value or NULL.
    let backend =
        unsafe { optional(cbm_runtime_getenv(c"MORI_IMPL_QUERY".as_ptr())) };
    let evaluator = *EVALUATOR.read().unwrap_or_else(|lock| lock.into_inner());
    if let Some(evaluator) = evaluator.filter(|_| backend != Some(c"c"))
        && let Some(result) =
            evaluate_rust(evaluator, store, query, project, &mut budget)
    {
        return result;
    }
    evaluate_native(store, query, project, &budget)
}

/// `None` when the evaluator does not support the query.
fn evaluate_rust(
    evaluator: Evaluate,
    store: &Store<'_>,
    query: &CStr,
    project: &CStr,
    budget: &mut Budget,
) -> Option<Result<Table, CString>> {
    let mut out = Collected::default();
    let sink = Sink {
        context: ptr::from_mut(&mut out).cast(),
        begin: collect_header,
        row: collect_row,
        storage_error: collect_error,
    };
    // SAFETY: Every pointer outlives the call.
    let status = unsafe {
        evaluator(
            database(store),
            c_str(query),
            c_str(project),
            budget_status,
            ptr::from_mut(budget).cast(),
            &sink,
        )
    };
    if status == UNSUPPORTED {
        return None;
    }
    log_debug(c"query_graph.evaluator", [c"backend", c"rust"], None);
    Some(match status {
        EVALUATED => Ok(Table {
            columns: out.columns,
            cells: out.cells,
            rows: out.rows,
            truncated: out.truncated,
            warning: out.warning,
            _owner: Owner::Rust(out.texts),
        }),
        DEADLINE => Err(DEADLINE_ERROR.to_owned()),
        CANCELLED => Err(CANCELLED_ERROR.to_owned()),
        ROW_CEILING => Err(ROW_CEILING_ERROR.to_owned()),
        _ => Err(out.error.unwrap_or_else(|| FAILED.to_owned())),
    })
}

fn evaluate_native(
    store: &Store<'_>,
    query: &CStr,
    project: &CStr,
    budget: &Budget,
) -> Result<Table, CString> {
    // SAFETY: Zero is a valid empty value of every field.
    let mut result: NativeResult = unsafe { std::mem::zeroed() };
    // SAFETY: Every pointer outlives the call, and Drop frees the result.
    let status = unsafe {
        cbm_cypher_execute_with_budget(
            store.as_ptr(),
            c_str(query),
            c_str(project),
            0,
            ffi_output::lend_mut(&mut result),
            budget,
        )
    };
    if status < 0 {
        // SAFETY: The result owns its error text.
        let error = unsafe { optional(result.error) };
        return Err(error.unwrap_or(FAILED).to_owned());
    }
    let count = result.column_count.max(0) as usize;
    let rows = result.row_count.max(0) as usize;
    // SAFETY: C allocated a pointer for each column, row and cell.
    unsafe {
        let copy = |cells: *const *const c_char| -> Vec<_> {
            (0..count).map(|index| *cells.add(index)).collect()
        };
        Ok(Table {
            columns: copy(result.columns),
            cells: (0..rows)
                .flat_map(|row| copy(*result.rows.add(row)))
                .collect(),
            rows,
            truncated: result.truncated,
            warning: optional(result.warning).map(CStr::to_owned),
            _owner: Owner::Native(result),
        })
    }
}

impl Table {
    /// The strings of one stretch of columns or cells.
    fn texts<'a>(
        &'a self,
        cells: &'a [*const c_char],
    ) -> impl Iterator<Item = Option<&'a CStr>> {
        // SAFETY: The owner keeps every string alive with the table.
        cells.iter().map(|cell| unsafe { optional(*cell) })
    }

    fn rows(&self, start: usize, count: usize) -> &[*const c_char] {
        let width = self.columns.len();
        &self.cells[start * width..(start + count) * width]
    }

    fn digest(&self) -> String {
        let mut hash = Hash::new(c"cbm.query_graph.materialization.v1");
        hash.number(self.columns.len() as u64);
        hash.number(self.rows as u64);
        hash.byte(self.truncated.into());
        hash.field(self.warning.as_deref().map(CStr::to_bytes));
        for text in self.texts(&self.columns).chain(self.texts(&self.cells)) {
            hash.field(text.map(CStr::to_bytes));
        }
        result_digest(hash)
    }
}

/// Whether the values of a column are names or paths that share prefixes.
fn is_prefix_column(column: &CStr) -> bool {
    matches!(
        column.to_bytes().rsplit(|byte| *byte == b'.').next(),
        Some(
            b"qualified_name"
                | b"qn"
                | b"file"
                | b"file_path"
                | b"path"
                | b"root_path"
                | b"source_file"
        )
    )
}

struct Page<'a> {
    table: &'a Table,
    offset: usize,
    /// The rows that the row limit allows.
    visible: usize,
    snapshot: &'a Snapshot<'a>,
    digest: &'a str,
}

impl Page<'_> {
    /// The most rows, up to `high`, whose reply fits. The size must grow with
    /// the rows.
    fn most_rows(
        high: usize,
        budget: usize,
        render: impl Fn(usize) -> Option<CString>,
    ) -> usize {
        let (mut best, mut low, mut end) = (0, 0, high + 1);
        while low < end {
            let middle = low + (end - 1 - low) / 2;
            if fits(&render(middle), budget) {
                best = middle;
                low = middle + 1;
            } else {
                end = middle;
            }
        }
        best
    }

    /// An estimate of the reply size, and how many rows to try. Without the
    /// bound, a small reply would first render 100k rows.
    fn estimate(&self, budget: usize) -> (usize, usize) {
        let size = |cells| -> usize {
            self.table
                .texts(cells)
                .map(|text| text.map_or(0, CStr::count_bytes) + 1)
                .sum()
        };
        let mut bytes = 256 + size(&self.table.columns);
        let mut fitting = 0;
        for row in 0..self.visible {
            bytes += 4 + size(self.table.rows(self.offset + row, 1));
            if bytes <= budget {
                fitting = row + 1;
            }
        }
        (bytes, self.visible.min(fitting + EXACT_HEADROOM))
    }

    fn json_in_budget(&self, budget: usize) -> (usize, Option<CString>) {
        let (_, high) = self.estimate(budget);
        let rows = Self::most_rows(high, budget, |rows| self.json(rows));
        (rows, self.json(rows))
    }

    fn tree_in_budget(&self, budget: usize) -> (usize, Option<CString>) {
        let (bytes, high) = self.estimate(budget);
        let few_rows = self.visible <= FULL_PROBE_ROWS;
        // Shared prefixes can make a page small whatever the estimate says.
        if few_rows && bytes <= FULL_PROBE_BYTES {
            let payload = self.tree(self.visible, true);
            if fits(&payload, budget) {
                return (self.visible, payload);
            }
        }
        let rows = Self::most_rows(high, budget, |rows| self.tree(rows, false));
        // With prefixes the size does not grow with the rows, so try each
        // larger page from the top.
        let high = if few_rows && bytes <= budget * 4 {
            self.visible
        } else {
            high
        };
        for more in (rows + 1..=high).rev() {
            let payload = self.tree(more, true);
            if fits(&payload, budget) {
                return (more, payload);
            }
        }
        (rows, self.tree(rows, true))
    }

    fn fields(&self, rows: usize) -> Fields<'_> {
        let table = self.table;
        let budget_hit = rows < self.visible;
        let next = self.offset + rows;
        let more = next < table.rows;
        let truncated = budget_hit || more || table.truncated;
        let mut out = Fields::default();
        out.add(c"returned", rows);
        out.add(c"total", table.rows);
        out.add(c"total_relation", relation(!table.truncated));
        out.add_if(self.offset > 0, c"offset", self.offset);
        out.add(c"has_more", truncated);
        out.add(c"truncated", truncated);
        let reason = if budget_hit {
            c"output_budget"
        } else if more {
            c"page_limit"
        } else {
            c"engine_limit"
        };
        out.add_if(truncated, c"truncation_reason", reason);
        if rows > 0 && more {
            if self.snapshot.has_cursors() {
                let token = self.snapshot.token(self.digest, next);
                out.add(c"next_cursor", crate::request::native(&token));
            }
            out.add(c"next_offset", next);
        } else if budget_hit && rows == 0 {
            out.add(
                c"hint",
                c"First row exceeds output budget; raise max_output_tokens.",
            );
        }
        if let Some(warning) = table.warning.as_deref() {
            out.add(c"warning", warning);
        }
        out.add_if(
            table.rows == 0 && !table.truncated,
            c"hint",
            c"Query returned no results. Use get_graph_schema() to see \
              available labels and edge types.",
        );
        out
    }

    fn tree(&self, rows: usize, share_prefixes: bool) -> Option<CString> {
        let table = self.table;
        let columns = &table.columns;
        let cells = table.rows(self.offset.min(table.rows), rows);
        let mut out = Tree::new();
        if share_prefixes && !cells.is_empty() {
            let prefixed: Vec<_> = table
                .texts(columns)
                .map(|column| column.is_some_and(is_prefix_column))
                .collect();
            // SAFETY: The table keeps its strings alive.
            unsafe { out.profiled(c"rows", columns, cells, None, &prefixed) };
        } else {
            out.header(c"rows", rows, columns);
            for row in 0..rows {
                let width = columns.len();
                let row = &cells[row * width..(row + 1) * width];
                out.append("  ");
                for (index, cell) in table.texts(row).enumerate() {
                    out.text(cell.unwrap_or(c""), index == 0);
                }
                out.append("\n");
            }
        }
        out.fields(&self.fields(rows));
        out.finish()
    }

    fn json(&self, rows: usize) -> Option<CString> {
        let table = self.table;
        let mut out = Json::object();
        out.key(c"columns");
        out.texts(table.texts(&table.columns).flatten());
        out.key(c"rows");
        out.open(b'[');
        for row in 0..rows {
            let cells = table.rows(self.offset + row, 1);
            out.texts(table.texts(cells).flatten());
        }
        out.close(b']');
        out.fields(&self.fields(rows));
        out.finish()
    }

    /// The reply when the columns or the first row pass the budget.
    fn floor(&self, json: bool) -> Option<CString> {
        let table = self.table;
        let mut fields = Fields::default();
        fields.add(c"columns_omitted", true);
        fields.add(c"returned", 0_i64);
        fields.add(c"total", table.rows);
        fields.add(c"total_relation", relation(!table.truncated));
        fields.add_if(self.offset > 0, c"offset", self.offset);
        fields.add(c"has_more", true);
        fields.add(c"truncated", true);
        fields.add(c"truncation_reason", c"output_budget");
        fields.add(
            c"hint",
            c"Column metadata or first row exceeds output budget; raise \
              max_output_tokens.",
        );
        if json {
            let mut out = Json::object();
            for key in [c"columns", c"rows"] {
                out.key(key);
                out.texts([]);
            }
            out.fields(&fields);
            return out.finish();
        }
        let mut out = Tree::new();
        let mut rows = Fields::default();
        rows.add(c"rows", 0_i64);
        out.fields(&rows);
        out.fields(&fields);
        out.finish()
    }
}

unsafe extern "C" {
    fn cbm_store_generation(
        store: *mut c_void,
        buffer: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_store_coverage_shadow_project(
        buffer: *mut c_char,
        size: usize,
        project: *const c_char,
    );
    fn cbm_mcp_read_request_cancelled(server: *mut c_void) -> bool;
    fn cbm_runtime_getenv(name: *const c_char) -> *const c_char;
    fn cbm_cypher_budget_start(
        cancelled: unsafe extern "C" fn(*mut c_void) -> bool,
        context: *mut c_void,
    ) -> Budget;
    fn cbm_cypher_budget_status(budget: *const Budget) -> c_int;
    fn cbm_cypher_execute_with_budget(
        store: *mut c_void,
        query: *const c_char,
        project: *const c_char,
        max_rows: c_int,
        out: *mut NativeResult,
        budget: *const Budget,
    ) -> c_int;
    fn cbm_cypher_result_free(out: *mut NativeResult);
}
