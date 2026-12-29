//! The report as a compact tree or as JSON. Both hold the same sections in
//! the same order.

use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_longlong};
use std::ptr;

use serde::{Serialize, Serializer};

use super::cycles::Cycles;

use crate::ffi_output::{self, c_str};
use crate::file_outline::request::TreeBuffer;
use crate::project_response::encode_text;
use crate::request::{Reply, lend, optional, to_json};

/// Members listed for one cycle.
const MAX_MEMBERS: usize = 20;

pub(super) enum Cell<'a> {
    Text(&'a CStr),
    Int(c_int),
    Real(f64),
    /// The tree joins the items with ";".
    List(Vec<&'a CStr>),
}

impl Cell<'_> {
    fn is_text(&self) -> bool {
        matches!(self, Self::Text(_) | Self::List(_))
    }

    fn tree(&self) -> Cow<'_, CStr> {
        match self {
            Self::Text(text) => Cow::Borrowed(text),
            Self::Int(value) => Cow::Owned(c_string(value.to_string())),
            Self::Real(value) => Cow::Owned(four_digits(*value)),
            Self::List(items) => Cow::Owned(join(items)),
        }
    }

    fn json(&self) -> Option<Json> {
        Some(match self {
            Self::Text(text) => Json::text(text)?,
            Self::Int(value) => Json::Int(*value),
            Self::Real(value) => Json::Real(*value),
            Self::List(items) => Json::List(
                items
                    .iter()
                    .map(|item| Json::text(item))
                    .collect::<Option<_>>()?,
            ),
        })
    }
}

fn c_string(text: String) -> CString {
    CString::new(text).expect("formatted text has no NUL")
}

fn join(items: &[&CStr]) -> CString {
    let items: Vec<_> = items.iter().map(|item| item.to_bytes()).collect();
    CString::new(items.join(&b';')).expect("C strings have no NUL")
}

/// `%.4g`, which Rust's formatter does not have.
fn four_digits(value: f64) -> CString {
    let mut out = [0_u8; 48];
    ffi_output::bytes(&out);
    // SAFETY: snprintf writes a terminated string within the buffer.
    unsafe {
        libc::snprintf(
            out.as_mut_ptr().cast(),
            out.len(),
            c"%.4g".as_ptr(),
            value as c_double,
        );
    }
    CStr::from_bytes_until_nul(&out)
        .expect("snprintf terminates")
        .to_owned()
}

#[derive(Serialize)]
#[serde(untagged)]
enum Json {
    Text(String),
    Int(c_int),
    Real(f64),
    Bool(bool),
    List(Vec<Json>),
    Object(Object),
}

impl Json {
    fn text(text: &CStr) -> Option<Self> {
        encode_text(text).map(|text| Self::Text(text.into_owned()))
    }

    fn name(name: &'static CStr) -> Self {
        Self::Text(key(name).to_owned())
    }
}

/// Members in the order they were added.
#[derive(Default)]
pub(super) struct Object(Vec<(&'static str, Json)>);

impl Serialize for Object {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

fn key(name: &'static CStr) -> &'static str {
    name.to_str().expect("section names are ASCII")
}

pub(super) enum Report {
    Tree(TreeBuffer),
    /// `None` once a string could not be encoded.
    Json(Option<Object>),
}

impl Report {
    pub(super) fn new(json: bool) -> Self {
        if json {
            Self::Json(Some(Object::default()))
        } else {
            let tree = TreeBuffer::default();
            // SAFETY: The empty buffer is initialized.
            unsafe { ffi_output::written(&tree, 1) };
            Self::Tree(tree)
        }
    }

    pub(super) fn is_json(&self) -> bool {
        matches!(self, Self::Json(_))
    }

    fn add(
        report: &mut Option<Object>,
        name: &'static CStr,
        value: Option<Json>,
    ) {
        match (report.as_mut(), value) {
            (Some(report), Some(value)) => report.0.push((key(name), value)),
            _ => *report = None,
        }
    }

    pub(super) fn text(&mut self, name: &'static CStr, text: &CStr) {
        match self {
            // SAFETY: C copies both strings into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_str(tree, c_str(name), c_str(text));
            },
            Self::Json(report) => Self::add(report, name, Json::text(text)),
        }
    }

    pub(super) fn int(&mut self, name: &'static CStr, value: c_int) {
        match self {
            // SAFETY: C copies the name into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_int(tree, c_str(name), value.into());
            },
            Self::Json(report) => {
                Self::add(report, name, Some(Json::Int(value)));
            }
        }
    }

    /// A table, left out when it has no rows.
    pub(super) fn section<'a, T, const N: usize>(
        &mut self,
        name: &'static CStr,
        columns: [&'static CStr; N],
        rows: &'a [T],
        cells: impl Fn(&'a T) -> [Cell<'a>; N],
    ) {
        if !rows.is_empty() {
            self.table(name, columns, rows, cells);
        }
    }

    pub(super) fn table<'a, T, const N: usize>(
        &mut self,
        name: &'static CStr,
        columns: [&'static CStr; N],
        rows: &'a [T],
        cells: impl Fn(&'a T) -> [Cell<'a>; N],
    ) {
        self.rows(name, columns, rows, cells, None);
    }

    /// A table whose first column holds paths. The tree lists their common
    /// directories once when that makes it shorter.
    pub(super) fn paths<'a, T, const N: usize>(
        &mut self,
        name: &'static CStr,
        columns: [&'static CStr; N],
        rows: &'a [T],
        cells: impl Fn(&'a T) -> [Cell<'a>; N],
    ) {
        if !rows.is_empty() {
            let prefixed = std::array::from_fn(|column| column == 0);
            self.rows(name, columns, rows, cells, Some(prefixed));
        }
    }

    fn rows<'a, T, const N: usize>(
        &mut self,
        name: &'static CStr,
        columns: [&'static CStr; N],
        rows: &'a [T],
        cells: impl Fn(&'a T) -> [Cell<'a>; N],
        prefixed: Option<[bool; N]>,
    ) {
        let rows = rows.iter().map(cells);
        match self {
            Self::Tree(tree) => {
                let rows: Vec<_> = rows.collect();
                let Some(first) = rows.first() else { return };
                let texts = first.each_ref().map(Cell::is_text);
                let cells: Vec<_> =
                    rows.iter().flatten().map(Cell::tree).collect();
                let cells: Vec<_> =
                    cells.iter().map(|cell| c_str(cell)).collect();
                let columns = columns.map(c_str);
                let (columns, column_count) = lend(&columns);
                let count = c_int::try_from(rows.len())
                    .expect("C counted the rows in an int");
                // SAFETY: C reads count * N cells and N columns, and copies
                // the text into the live buffer.
                unsafe {
                    cbm_tree_table_rows_profiled(
                        tree,
                        c_str(name),
                        count,
                        columns,
                        column_count,
                        lend(&cells).0,
                        lend(&texts).0,
                        prefixed
                            .as_ref()
                            .map_or(ptr::null(), |flags| lend(flags).0),
                    );
                }
            }
            Self::Json(report) => {
                let rows = rows
                    .map(|row| {
                        row.iter()
                            .map(Cell::json)
                            .collect::<Option<_>>()
                            .map(Json::List)
                    })
                    .collect::<Option<_>>();
                let section = rows.map(|rows| {
                    let columns = columns.map(Json::name).into();
                    Json::Object(Object(vec![
                        ("cols", Json::List(columns)),
                        ("rows", Json::List(rows)),
                    ]))
                });
                Self::add(report, name, section);
            }
        }
    }

    /// The JSON form is a plain list, because the rows have one column.
    pub(super) fn patterns(&mut self, patterns: &[&CStr]) {
        const NAME: &CStr = c"relationship_patterns";
        if patterns.is_empty() {
            return;
        }
        match self {
            Self::Tree(_) => {
                self.table(NAME, [c"pattern"], patterns, |row| {
                    [Cell::Text(row)]
                });
            }
            Self::Json(report) => {
                let list = patterns
                    .iter()
                    .map(|pattern| Json::text(pattern))
                    .collect::<Option<_>>();
                Self::add(report, NAME, list.map(Json::List));
            }
        }
    }

    /// Edges into other repositories. The tree has only their total.
    pub(super) fn cross_repo_links(&mut self, types: &[(&'static CStr, c_int)]) {
        let total: c_int = types.iter().map(|(_, count)| count).sum();
        if total <= 0 {
            return;
        }
        match self {
            Self::Tree(_) => self.int(c"cross_repo_links_total", total),
            Self::Json(report) => {
                let links = types
                    .iter()
                    .map(|(name, count)| (key(name), Json::Int(*count)))
                    .chain([("total", Json::Int(total))])
                    .collect();
                Self::add(
                    report,
                    c"cross_repo_links",
                    Some(Json::Object(Object(links))),
                );
            }
        }
    }

    pub(super) fn cycles(
        &mut self,
        cycles: &Cycles,
        scanned: c_int,
        partial: bool,
        name: impl Fn(i64) -> CString,
    ) {
        self.int(c"call_edges_scanned", scanned);
        self.int(c"cycles_total", cycles.total as c_int);
        let shown = cycles.shown.iter().map(|members| {
            let names: Vec<_> = members
                .iter()
                .take(MAX_MEMBERS)
                .map(|id| name(*id))
                .collect();
            (members.len(), names)
        });
        match self {
            Self::Tree(tree) => {
                if partial {
                    // SAFETY: C copies the strings into the live buffer.
                    unsafe {
                        cbm_tree_scalar_bool(
                            tree,
                            c_str(c"cycles_partial"),
                            true,
                        );
                        cbm_tree_scalar_str(
                            tree,
                            c_str(c"cycles_hint"),
                            c_str(c"call graph exceeded the scan budget; cycle list may be incomplete"),
                        );
                    }
                }
                let count = cycles.shown.len();
                if cycles.total > count {
                    append(
                        tree,
                        format!(
                            "cycles_omitted: {}  (showing the first {count})\n",
                            cycles.total - count,
                        ),
                    );
                }
                append(
                    tree,
                    format!(
                        "cycles: {count}  (rows: size members; circular CALLS dependencies)\n",
                    ),
                );
                for (size, names) in shown {
                    let more = (size > names.len())
                        .then(|| c_string(format!("+{}", size - names.len())));
                    let names: Vec<_> = names
                        .iter()
                        .chain(&more)
                        .map(CString::as_c_str)
                        .collect();
                    append(tree, format!("  {size}"));
                    // SAFETY: C copies the cell into the live buffer.
                    unsafe {
                        cbm_tree_cell_str(tree, c_str(&join(&names)), false);
                    }
                    append(tree, "\n".to_owned());
                }
            }
            Self::Json(report) => {
                let shown = shown
                    .map(|(size, names)| {
                        let names = names
                            .iter()
                            .map(|name| Json::text(name))
                            .collect::<Option<_>>()?;
                        Some(Json::Object(Object(vec![
                            ("size", Json::Int(size as c_int)),
                            ("members", Json::List(names)),
                        ])))
                    })
                    .collect::<Option<_>>();
                Self::add(report, c"cycles_partial", Some(Json::Bool(partial)));
                Self::add(report, c"cycles", shown.map(Json::List));
            }
        }
    }

    pub(super) fn finish(self) -> Reply {
        let json;
        let payload = match &self {
            Self::Tree(tree) if tree.oom => None,
            // SAFETY: The buffer owns its terminated text until it is dropped.
            Self::Tree(tree) => unsafe { optional(tree.data) },
            Self::Json(report) => {
                json = report.as_ref().and_then(to_json);
                json.as_deref()
            }
        };
        payload.map_or_else(|| Reply::error(c"out of memory"), Reply::text)
    }
}

fn append(tree: &mut TreeBuffer, text: String) {
    // SAFETY: C copies the text into the live buffer.
    unsafe { cbm_sb_append(tree, c_str(&c_string(text))) };
}

unsafe extern "C" {
    fn cbm_sb_append(tree: *mut TreeBuffer, text: *const c_char);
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
    fn cbm_tree_cell_str(
        tree: *mut TreeBuffer,
        text: *const c_char,
        first: bool,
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
