//! The answer as a compact tree or as JSON, within the output budget. Both
//! hold the same fields in the same order.

use std::ffi::{CStr, CString, c_char, c_int, c_longlong};

use super::arguments::{Page, Walk};
use super::cursor::Cursors;
use super::{Graph, native::NodeHop};
use crate::ffi_output::{self, c_str};
use crate::file_outline::request::TreeBuffer;
use crate::project_response::encode_text;
use crate::request::{lend, optional, to_json};

enum Cell<'a> {
    Text(&'a CStr),
    Int(c_int),
}

struct Column {
    name: &'static CStr,
    text: bool,
    /// The tree lists common prefixes of the column once when that makes it
    /// shorter.
    prefixed: bool,
}

const fn prefixed(name: &'static CStr) -> Column {
    Column {
        name,
        text: true,
        prefixed: true,
    }
}

const fn text(name: &'static CStr) -> Column {
    Column {
        name,
        text: true,
        prefixed: false,
    }
}

const fn number(name: &'static CStr) -> Column {
    Column {
        name,
        text: false,
        prefixed: false,
    }
}

const FILES: [Column; 1] = [prefixed(c"path")];
const SEEDS: [Column; 6] = [
    text(c"qn"),
    text(c"label"),
    text(c"file"),
    number(c"start"),
    number(c"end"),
    text(c"seed_reason"),
];
/// The last two are there only when the request asks for `via`.
const IMPACTED: [Column; 6] = [
    prefixed(c"qn"),
    text(c"label"),
    prefixed(c"file"),
    number(c"hop"),
    prefixed(c"via_qn"),
    text(c"via_edge"),
];
const MODULES: [Column; 2] = [prefixed(c"module"), number(c"count")];

enum Out {
    Tree(TreeBuffer),
    /// The members so far, or `None` once a string could not be encoded.
    Json(Option<Vec<u8>>),
}

impl Out {
    fn new(json: bool) -> Self {
        if json {
            return Self::Json(Some(Vec::new()));
        }
        let tree = TreeBuffer::default();
        ffi_output::lend(&tree);
        Self::Tree(tree)
    }

    /// Append `"key":value` to the JSON members.
    fn member(json: &mut Option<Vec<u8>>, key: &str, value: Option<Vec<u8>>) {
        let (Some(members), Some(value)) = (json.as_mut(), value) else {
            *json = None;
            return;
        };
        members.push(if members.is_empty() { b'{' } else { b',' });
        members.extend(format!("\"{key}\":").as_bytes());
        members.extend(value);
    }

    fn text(&mut self, key: &str, value: &CStr) {
        match self {
            // SAFETY: C copies both strings into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_str(tree, c_str(&name(key)), c_str(value));
            },
            Self::Json(json) => Self::member(json, key, json_text(value)),
        }
    }

    fn int(&mut self, key: &str, value: usize) {
        match self {
            // SAFETY: C copies the key into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_int(
                    tree,
                    c_str(&name(key)),
                    value as c_longlong,
                );
            },
            Self::Json(json) => {
                Self::member(json, key, Some(value.to_string().into()));
            }
        }
    }

    fn flag(&mut self, key: &str, value: bool) {
        match self {
            // SAFETY: C copies the key into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_bool(tree, c_str(&name(key)), value);
            },
            Self::Json(json) => {
                Self::member(json, key, Some(value.to_string().into()));
            }
        }
    }

    /// A list in JSON, joined with commas in the tree.
    fn names(&mut self, key: &str, names: &[CString]) {
        match self {
            Self::Tree(_) => {
                let names: Vec<_> =
                    names.iter().map(|name| name.to_bytes()).collect();
                let names = CString::new(names.join(&b','));
                self.text(key, &names.expect("C strings have no NUL"));
            }
            Self::Json(json) => {
                let names: Option<Vec<_>> =
                    names.iter().map(|name| json_text(name)).collect();
                Self::member(json, key, names.map(|names| list(&names)));
            }
        }
    }

    /// `cells` holds the rows one after the other.
    fn table(&mut self, key: &str, columns: &[Column], cells: &[Cell<'_>]) {
        match self {
            Self::Tree(tree) => tree_table(tree, &name(key), columns, cells),
            Self::Json(json) => {
                let rows = json_rows(columns, cells);
                Self::member(json, key, rows.map(|rows| list(&rows)));
            }
        }
    }

    /// A list of JSON rows.
    fn rows(&mut self, key: &str, rows: &[Vec<u8>]) {
        if let Self::Json(json) = self {
            Self::member(json, key, Some(list(rows)));
        }
    }

    /// Empty when memory ran out.
    fn finish(self) -> CString {
        match self {
            Self::Tree(tree) if tree.oom => CString::default(),
            // SAFETY: The buffer owns its terminated text until it is dropped.
            Self::Tree(tree) => unsafe { optional(tree.data) }
                .map(CStr::to_owned)
                .unwrap_or_default(),
            Self::Json(json) => json
                .and_then(|mut json| {
                    json.push(b'}');
                    CString::new(json).ok()
                })
                .unwrap_or_default(),
        }
    }
}

fn name(key: &str) -> CString {
    CString::new(key).expect("keys have no NUL")
}

fn json_text(text: &CStr) -> Option<Vec<u8>> {
    to_json(&encode_text(text)?).map(CString::into_bytes)
}

fn list(items: &[Vec<u8>]) -> Vec<u8> {
    [b"[", &items.join(&b',')[..], b"]"].concat()
}

/// Every row as an object, or as a plain value when there is one column.
fn json_rows(columns: &[Column], cells: &[Cell<'_>]) -> Option<Vec<Vec<u8>>> {
    cells
        .chunks(columns.len())
        .map(|row| match row {
            [cell] => cell.json(),
            _ => json_row(columns, row),
        })
        .collect()
}

fn json_row(columns: &[Column], row: &[Cell<'_>]) -> Option<Vec<u8>> {
    let mut json = Some(Vec::new());
    for (column, cell) in columns.iter().zip(row) {
        let key = column.name.to_str().expect("column names are ASCII");
        Out::member(&mut json, key, cell.json());
    }
    json.map(|mut json| {
        json.push(b'}');
        json
    })
}

impl Cell<'_> {
    fn json(&self) -> Option<Vec<u8>> {
        match self {
            Self::Text(text) => json_text(text),
            Self::Int(value) => Some(value.to_string().into()),
        }
    }
}

fn tree_table(
    tree: &mut TreeBuffer,
    key: &CStr,
    columns: &[Column],
    cells: &[Cell<'_>],
) {
    let numbers: Vec<_> = cells
        .iter()
        .map(|cell| match cell {
            Cell::Text(_) => CString::default(),
            Cell::Int(value) => name(&value.to_string()),
        })
        .collect();
    let cells: Vec<_> = cells
        .iter()
        .zip(&numbers)
        .map(|(cell, number)| match cell {
            Cell::Text(text) => c_str(text),
            Cell::Int(_) => c_str(number),
        })
        .collect();
    let names: Vec<_> = columns.iter().map(|c| c_str(c.name)).collect();
    let texts: Vec<_> = columns.iter().map(|c| c.text).collect();
    let prefixed: Vec<_> = columns.iter().map(|c| c.prefixed).collect();
    let (names, column_count) = lend(&names);
    let rows = c_int::try_from(cells.len() / columns.len())
        .expect("a page has at most 5000 rows");
    // SAFETY: C reads the column arrays and the cells of all rows, and copies
    // the text into the live buffer.
    unsafe {
        cbm_tree_table_rows_profiled(
            tree,
            c_str(key),
            rows,
            names,
            column_count,
            lend(&cells).0,
            lend(&texts).0,
            lend(&prefixed).0,
        );
    }
}

/// The rows of one list that the answer shows.
struct Window {
    start: usize,
    shown: usize,
    total: usize,
    /// The request asked for no rows.
    closed: bool,
}

impl Window {
    fn new(page: &Page, total: usize) -> Self {
        // Neither is negative.
        let start = (page.offset as usize).min(total);
        Self {
            start,
            shown: (total - start).min(page.limit as usize),
            total,
            closed: page.limit == 0,
        }
    }

    fn end(&self) -> usize {
        self.start + self.shown
    }

    fn has_more(&self) -> bool {
        self.end() < self.total
    }

    fn of<'a, T>(&self, rows: &'a [T]) -> &'a [T] {
        &rows[self.start..self.end()]
    }
}

pub(super) struct Answer<'a> {
    pub(super) base: &'a CStr,
    pub(super) merge_base: &'a CStr,
    pub(super) direction: &'a CStr,
    pub(super) walk: Option<&'a Walk>,
    pub(super) files: &'a [CString],
    pub(super) graph: &'a Graph,
    /// `None` when the snapshot is incomplete.
    pub(super) cursors: Option<Cursors<'a>>,
    pub(super) list_seeds: bool,
    pub(super) want_symbols: bool,
    pub(super) json: bool,
    pub(super) max_bytes: usize,
}

struct Windows {
    changed: Window,
    seeds: Window,
    impacted: Window,
    modules: Window,
}

/// The JSON rows of the lists that shrink one row at a time. Encoding them is
/// most of the work, so it happens once and not for every size.
struct JsonRows {
    seeds: Vec<Vec<u8>>,
    impacted: Vec<Vec<u8>>,
}

/// The number of leading `rows` that take up to `room` bytes without their
/// commas. A list with more rows cannot fit.
fn at_most(rows: &[Vec<u8>], room: usize) -> usize {
    let mut used = 0;
    rows.iter()
        .take_while(|row| {
            used += row.len();
            used <= room
        })
        .count()
}

/// How far the answer was cut to fit the budget.
#[derive(Clone, Copy, PartialEq)]
enum Budget {
    Fits,
    Reduced,
    /// Nothing is left to leave out.
    Floor,
}

impl Answer<'_> {
    /// Leave out whole rows until the answer fits: first the modules and the
    /// file names, then seeds and impacted definitions one by one. Prefixes in
    /// the tree can make N rows shorter than N-1, so every size is tried. JSON
    /// skips the sizes whose rows alone are over the budget.
    pub(super) fn render(
        &self,
        changed: &Page,
        seeds: &Page,
        impacted: &Page,
        modules: &Page,
    ) -> CString {
        let mut windows = Windows {
            changed: Window::new(changed, self.files.len()),
            seeds: Window::new(seeds, self.graph.seeds.len()),
            impacted: Window::new(impacted, self.graph.impacted().len()),
            modules: Window::new(modules, self.module_rows().len()),
        };
        let rows = if self.json {
            let Some(rows) = self.json_rows(&windows) else {
                return CString::default();
            };
            Some(rows)
        } else {
            None
        };
        let mut budget = Budget::Fits;
        loop {
            let text = self.write(&windows, budget, rows.as_ref());
            if text.count_bytes() <= self.max_bytes {
                return text;
            }
            if windows.modules.shown > 0 {
                windows.modules.shown = 0;
            } else if windows.changed.shown > 0 {
                windows.changed.shown = 0;
            } else if windows.seeds.shown > 0 {
                windows.seeds.shown -= 1;
                if let Some(rows) = &rows {
                    let impacted = &rows.impacted[..windows.impacted.shown];
                    let used = impacted.iter().map(Vec::len).sum();
                    let room = self.max_bytes.saturating_sub(used);
                    let most = at_most(&rows.seeds, room);
                    windows.seeds.shown = windows.seeds.shown.min(most);
                }
            } else if windows.impacted.shown > 0 {
                windows.impacted.shown -= 1;
                if let Some(rows) = &rows {
                    let most = at_most(&rows.impacted, self.max_bytes);
                    windows.impacted.shown = windows.impacted.shown.min(most);
                }
            } else if budget != Budget::Floor {
                budget = Budget::Floor;
                continue;
            } else {
                return self.floor();
            }
            budget = Budget::Reduced;
        }
    }

    /// The module counts, with one row for the modules past the limit.
    fn module_rows(&self) -> Vec<(&CStr, c_int)> {
        let modules = &self.graph.modules;
        let other =
            (modules.overflow > 0).then_some((c"(other)", modules.overflow));
        modules
            .rows
            .iter()
            .map(|(name, count)| (name.as_c_str(), *count))
            .chain(other)
            .collect()
    }

    fn json_rows(&self, windows: &Windows) -> Option<JsonRows> {
        let seeds: &[_] = if self.list_seeds {
            &self.seeds(&windows.seeds)
        } else {
            &[]
        };
        Some(JsonRows {
            seeds: json_rows(&SEEDS, seeds)?,
            impacted: json_rows(
                self.impacted_columns(),
                &self.impacted(&windows.impacted),
            )?,
        })
    }

    /// `rows` is there for JSON.
    fn write(
        &self,
        windows: &Windows,
        budget: Budget,
        rows: Option<&JsonRows>,
    ) -> CString {
        let mut out = Out::new(self.json);
        let saturated = self.graph.saturated();
        let relation = if saturated { c"gte" } else { c"eq" };
        out.text("base", self.base);
        out.text("merge_base", self.merge_base);
        out.text("direction", self.direction);
        if let Some(walk) = self.walk {
            out.names("edge_types", &walk.types);
            out.flag("fixpoint", walk.fixpoint);
        }
        if budget != Budget::Fits {
            out.text("truncation_reason", c"output_budget");
            out.int("max_output_bytes", self.max_bytes);
        }
        if budget == Budget::Floor {
            out.flag("output_budget_floor_exceeded", true);
        }
        if saturated {
            out.flag("engine_saturated", true);
        }
        if self.cursors.is_none() {
            out.flag("snapshot_cursor_unavailable", true);
        }

        let changed = &windows.changed;
        out.int("changed_total", changed.total);
        out.int("changed_returned", changed.shown);
        self.continuation(&mut out, "changed", 'c', changed);
        let cells: Vec<_> = changed
            .of(self.files)
            .iter()
            .map(|f| Cell::Text(f))
            .collect();
        self.table(&mut out, "changed_files", &FILES, &cells);

        out.int("seed_symbols", self.graph.seed_count);
        let seeds = &windows.seeds;
        if self.list_seeds {
            out.int("seed_total", seeds.total);
            out.int("seed_returned", seeds.shown);
            self.continuation(&mut out, "seed", 's', seeds);
            match rows {
                Some(rows) => out.rows("seeds", &rows.seeds[..seeds.shown]),
                // Unlike the other tables, an empty one keeps its header in
                // the tree.
                None => out.table("seeds", &SEEDS, &self.seeds(seeds)),
            }
        }

        let impacted = &windows.impacted;
        if self.want_symbols || self.json {
            out.int("impacted_total", impacted.total);
            out.text("impacted_total_relation", relation);
            out.int("impacted_shown", impacted.shown);
            match rows {
                Some(rows) => {
                    out.rows("impacted", &rows.impacted[..impacted.shown]);
                }
                None => self.table(
                    &mut out,
                    "impacted",
                    self.impacted_columns(),
                    &self.impacted(impacted),
                ),
            }
            self.continuation(&mut out, "impacted", 'i', impacted);
        }

        let modules = &windows.modules;
        if self.want_symbols {
            out.int("module_total", modules.total);
            out.text("module_total_relation", relation);
            out.int("module_returned", modules.shown);
            self.continuation(&mut out, "module", 'm', modules);
            let rows = self.module_rows();
            let cells: Vec<_> = modules
                .of(&rows)
                .iter()
                .flat_map(|(name, count)| [Cell::Text(name), Cell::Int(*count)])
                .collect();
            self.table(&mut out, "impacted_modules", &MODULES, &cells);
            if saturated && !self.json {
                out.text("hint", c"impact hit the safety ceiling — narrow with a lower 'depth' or a smaller diff");
            }
        }
        let truncated = saturated
            || budget != Budget::Fits
            || changed.has_more()
            || seeds.has_more()
            || impacted.has_more()
            || modules.has_more();
        if truncated || self.json {
            out.flag("truncated", truncated);
        }
        out.finish()
    }

    /// The tree leaves out a table without rows.
    fn table(
        &self,
        out: &mut Out,
        key: &str,
        columns: &[Column],
        cells: &[Cell<'_>],
    ) {
        if self.json || !cells.is_empty() {
            out.table(key, columns, cells);
        }
    }

    /// Whether rows follow, and how to ask for them.
    fn continuation(
        &self,
        out: &mut Out,
        list: &str,
        stream: char,
        window: &Window,
    ) {
        out.flag(&format!("{list}_has_more"), window.has_more());
        if !window.has_more() {
            return;
        }
        if window.shown == 0 {
            let needed = if window.closed {
                "positive_limit"
            } else {
                "higher_budget"
            };
            out.flag(&format!("{list}_continuation_requires_{needed}"), true);
            return;
        }
        out.int(&format!("{list}_next_offset"), window.end());
        if let Some(cursors) = &self.cursors {
            let cursor = name(&cursors.encode(stream, window.end()));
            out.text(&format!("{list}_next_cursor"), &cursor);
        }
    }

    fn seeds(&self, window: &Window) -> Vec<Cell<'_>> {
        window
            .of(&self.graph.seeds)
            .iter()
            .flat_map(|seed| {
                [
                    Cell::Text(&seed.qn),
                    Cell::Text(&seed.label),
                    Cell::Text(&seed.file),
                    Cell::Int(seed.start),
                    Cell::Int(seed.end),
                    Cell::Text(seed.reason()),
                ]
            })
            .collect()
    }

    fn via(&self) -> bool {
        self.walk.is_some_and(|walk| walk.via)
    }

    fn impacted_columns(&self) -> &'static [Column] {
        &IMPACTED[..if self.via() { 6 } else { 4 }]
    }

    /// The rows are sorted by hop. The tree sorts the ones it shows by name,
    /// so that rows with a common prefix are next to each other.
    fn impacted(&self, window: &Window) -> Vec<Cell<'_>> {
        let mut rows: Vec<&NodeHop> =
            window.of(self.graph.impacted()).iter().collect();
        if !self.json {
            rows.sort_by_key(|row| (row.node.qualified_name(), row.hop));
        }
        let mut cells =
            Vec::with_capacity(rows.len() * self.impacted_columns().len());
        for row in rows {
            cells.extend([
                Cell::Text(row.node.qualified_name()),
                Cell::Text(row.node.label()),
                Cell::Text(row.node.file_path()),
                Cell::Int(row.hop),
            ]);
            if self.via() {
                let (parent, edge) = self.graph.via(row.node.id);
                cells.extend([Cell::Text(parent), Cell::Text(edge)]);
            }
        }
        cells
    }

    /// The answer when even its fixed fields pass the budget.
    fn floor(&self) -> CString {
        let mut out = Out::new(self.json);
        out.text("truncation_reason", c"output_budget");
        out.flag("truncated", true);
        out.flag("output_budget_floor_exceeded", true);
        if self.graph.saturated() {
            out.flag("engine_saturated", true);
        }
        out.int("max_output_bytes", self.max_bytes);
        out.text("hint", c"mandatory detect_changes metadata exceeds the budget; raise max_output_tokens (no path or identifier was sliced)");
        out.finish()
    }
}

unsafe extern "C" {
    fn cbm_tree_scalar_str(
        tree: *mut TreeBuffer,
        key: *const c_char,
        text: *const c_char,
    );
    fn cbm_tree_scalar_int(
        tree: *mut TreeBuffer,
        key: *const c_char,
        value: c_longlong,
    );
    fn cbm_tree_scalar_bool(
        tree: *mut TreeBuffer,
        key: *const c_char,
        value: bool,
    );
    fn cbm_tree_table_rows_profiled(
        tree: *mut TreeBuffer,
        key: *const c_char,
        rows: c_int,
        columns: *const *const c_char,
        column_count: c_int,
        cells: *const *const c_char,
        string_columns: *const bool,
        prefix_columns: *const bool,
    );
}
