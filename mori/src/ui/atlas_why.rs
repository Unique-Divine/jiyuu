//! The Why view: "when does this run?"
//!
//! For a symbol, its callers or callees with the guards around each call
//! site: the enclosing if, switch, loop, ternary and catch conditions, found
//! by walking up the parse tree from the call's line. Guards say what the
//! code wraps the call in. They are not proven path conditions.
//!
//! This costs no indexing time: CALLS edges carry the call-site line, and the
//! few files involved are parsed per request.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::ptr::{self, NonNull};

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::ffi_output;
use crate::lang_specs::lang;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::source_text::source_text;
use crate::ui_atlas::{
    Store, Text, c_bytes, column, int, json, json_int, reply_to_c, sql_text,
};
use crate::ui_handler::cache_path;

/// Files parsed per request.
const MAX_FILES: usize = 32;
const MAX_SOURCE: u64 = 2 << 20;
const MAX_PATH: usize = 2047;
/// Guards kept per call site, innermost first.
const MAX_GUARDS: usize = 12;
/// Condition text that reaches this length gets a "…" marker.
const MAX_CONDITION: usize = 156;
/// Callers or callees per reply.
const MAX_ENTRIES: i64 = 25;
const PARSE_TIMEOUT_US: i64 = 2_000_000;

unsafe extern "C" {
    fn cbm_language_for_extension(extension: *const c_char) -> c_int;
    fn cbm_extract_file(
        source: *const c_char,
        len: c_int,
        language: c_int,
        project: *const c_char,
        path: *const c_char,
        timeout_us: i64,
        defines: *const *const c_char,
        includes: *const *const c_char,
    ) -> *mut c_void;
    fn cbm_free_result(result: *mut c_void);
    fn cbm_ffi_result_node_at_row(result: *const c_void, row: u32) -> RawNode;
}

struct ParsedFile {
    source: Vec<u8>,
    result: NonNull<c_void>,
}

impl Drop for ParsedFile {
    fn drop(&mut self) {
        // SAFETY: this value owns the extraction result.
        unsafe { cbm_free_result(self.result.as_ptr()) };
    }
}

impl ParsedFile {
    fn parse(root: &[u8], project: &CStr, path: &[u8]) -> Option<Self> {
        let full =
            CString::new(Text::cut(&[root, b"/", path].concat(), MAX_PATH).0)
                .ok()?;
        let full = cache_path(&full)?;
        if !(1..=MAX_SOURCE).contains(&fs::metadata(full).ok()?.len()) {
            return None;
        }
        let mut source = source_text(&fs::read(full).ok()?).into_owned();
        let len = c_int::try_from(source.len()).ok()?;
        source.push(0);
        ffi_output::bytes(&source);

        let dot = path.iter().rposition(|&byte| byte == b'.');
        let extension =
            CString::new(dot.map_or(&b""[..], |dot| &path[dot..])).ok()?;
        let path = CString::new(path).ok()?;
        // SAFETY: every pointer is a live NUL-terminated string, and the
        // extractor accepts missing define and include lists.
        let result = unsafe {
            let language =
                cbm_language_for_extension(ffi_output::c_str(&extension));
            if language == lang::COUNT {
                return None;
            }
            cbm_extract_file(
                source.as_ptr().cast(),
                len,
                language,
                ffi_output::c_str(project),
                ffi_output::c_str(&path),
                PARSE_TIMEOUT_US,
                ptr::null(),
                ptr::null(),
            )
        };
        source.pop();
        let result = NonNull::new(result)?;
        Some(Self { source, result })
    }
}

/// The caller files one request has parsed, with those it could not.
struct Files<'a> {
    root: &'a [u8],
    project: &'a CStr,
    parsed: Vec<(Vec<u8>, Option<ParsedFile>)>,
}

impl Files<'_> {
    fn get(&mut self, path: &[u8]) -> Option<&ParsedFile> {
        let index = match self.parsed.iter().position(|(held, _)| held == path) {
            Some(index) => index,
            None if self.parsed.len() == MAX_FILES => return None,
            None => {
                let file = ParsedFile::parse(self.root, self.project, path);
                self.parsed.push((path.to_vec(), file));
                self.parsed.len() - 1
            }
        };
        self.parsed[index].1.as_ref()
    }

    /// The guards around the call on a 1-based `line`. `None` when the file
    /// could not be parsed.
    fn guards(&mut self, path: &[u8], line: i32) -> Option<CallSite> {
        let file = self.get(path)?;
        let row = u32::try_from(line).ok()?.checked_sub(1)?;
        // SAFETY: the result stays live while `file` is borrowed.
        let node =
            unsafe { cbm_ffi_result_node_at_row(file.result.as_ptr(), row) };
        if node.is_null() {
            return None;
        }
        // SAFETY: as above, the tree outlives every node below.
        let node = unsafe { BorrowedNode::from_root(&node) };
        Some(call_site(&file.source, node))
    }
}

#[derive(Serialize)]
struct Guard {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cond: Option<Text>,
    /// The call is in the alternative of the condition.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    negated: bool,
}

#[derive(Serialize)]
struct CallSite {
    guards: Vec<Guard>,
    #[serde(rename = "loop", skip_serializing_if = "std::ops::Not::not")]
    in_loop: bool,
}

/// A condition on one line, without one layer of parentheses.
fn condition_text(source: &[u8]) -> Text {
    let mut out = Vec::new();
    let mut in_space = false;
    for &byte in source {
        if out.len() >= MAX_CONDITION {
            break;
        }
        if matches!(byte, b'\n' | b'\t' | b'\r' | b' ') {
            in_space = true;
            continue;
        }
        if in_space && !out.is_empty() {
            out.push(b' ');
        }
        in_space = false;
        out.push(byte);
    }
    if out.len() >= MAX_CONDITION {
        out.extend("…".bytes());
    }
    if let Some(end) = out.iter().position(|&byte| byte == 0) {
        out.truncate(end);
    }
    if let [b'(', inner @ .., b')'] = &*out {
        out = inner.to_vec();
    }
    Text(out)
}

/// What a node of this grammar type means for the code inside it.
fn guard_kind(kind: &str) -> Option<&'static str> {
    let has = |needles: &[&str]| needles.iter().any(|part| kind.contains(part));
    if has(&["if_", "elif"]) || kind == "if" {
        Some("if")
    } else if has(&["conditional_expression", "ternary"]) {
        Some("ternary")
    } else if has(&["case", "when_"]) {
        Some("case")
    } else if has(&["switch", "match"]) {
        Some("switch")
    } else if has(&["while", "for", "do_statement", "loop", "repeat"]) {
        Some("loop")
    } else if has(&["catch", "except", "rescue"]) {
        Some("catch")
    } else {
        None
    }
}

/// Collect the guards between a call and its enclosing function, outermost
/// first.
fn call_site(source: &[u8], call: BorrowedNode<'_>) -> CallSite {
    let mut guards: Vec<Guard> = Vec::new();
    let mut in_loop = false;
    let mut inner = call;
    while let Some(node) = inner.parent() {
        let child = std::mem::replace(&mut inner, node).range();
        let kind = node.kind().to_str().unwrap_or_default();
        if ["function", "method", "lambda", "closure"]
            .iter()
            .any(|part| kind.contains(part))
            || guards.len() == MAX_GUARDS
        {
            break;
        }
        let Some(kind) = guard_kind(kind) else {
            continue;
        };
        in_loop |= kind == "loop";
        // The case already names the value its switch head tests.
        if kind == "switch"
            && guards.last().is_some_and(|guard| guard.kind == "case")
        {
            continue;
        }
        let mut condition = node.field(c"condition");
        if kind == "case" {
            condition = condition.or_else(|| node.field(c"value"));
        }
        let negated = matches!(kind, "if" | "ternary")
            && node.field(c"alternative").is_some_and(|alternative| {
                let range = alternative.range();
                range.start <= child.start && child.end <= range.end
            });
        guards.push(Guard {
            kind,
            cond: condition
                .map(|condition| {
                    let range = condition.range();
                    let end = range.end.min(source.len());
                    condition_text(source.get(range.start..end).unwrap_or(b""))
                })
                .filter(|text| !text.0.is_empty()),
            negated,
        });
    }
    guards.reverse();
    CallSite { guards, in_loop }
}

fn project_root(db: &Connection, project: &[u8]) -> Option<Vec<u8>> {
    db.query_row(
        "SELECT root_path FROM projects WHERE name=?1",
        [sql_text(project)],
        |row| Ok(Text::cut(column(row, 0).unwrap_or_default(), 1023).0),
    )
    .ok()
    .filter(|root| !root.is_empty())
}

#[derive(Serialize)]
struct Symbol {
    id: i64,
    name: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_path: Option<Text>,
}

#[derive(Serialize)]
struct Entry {
    id: i64,
    name: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    qualified_name: Option<Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_path: Option<Text>,
    more: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<i32>,
    /// How many targets the resolver saw when it was not certain.
    #[serde(skip_serializing_if = "Option::is_none")]
    candidates: Option<i32>,
    #[serde(flatten)]
    site: CallSite,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    guards_unavailable: bool,
}

#[derive(Serialize)]
struct Why {
    symbol: Symbol,
    direction: &'static str,
    total: i64,
    entries: Vec<Entry>,
    guards_unavailable: usize,
    sources_readable: bool,
}

/// How a request names its symbol.
pub(super) enum Selector<'a> {
    Id(i64),
    /// A missing name matches nothing.
    QualifiedName(Option<&'a [u8]>),
}

fn symbol(
    db: &Connection,
    project: &[u8],
    selector: &Selector<'_>,
) -> Option<Symbol> {
    let read = |row: &rusqlite::Row<'_>| {
        let text =
            |index, max| Text::cut(column(row, index).unwrap_or_default(), max);
        Ok(Symbol {
            id: int(row, 0),
            name: text(1, 255),
            file_path: Some(text(2, 1023)).filter(|path| !path.0.is_empty()),
        })
    };
    match selector {
        Selector::Id(id) => db.query_row(
            "SELECT id, name, file_path FROM nodes \
             WHERE project=?1 AND id=?2 LIMIT 1",
            params![sql_text(project), id],
            read,
        ),
        Selector::QualifiedName(name) => db.query_row(
            "SELECT id, name, file_path FROM nodes \
             WHERE project=?1 AND qualified_name=?2 ORDER BY id LIMIT 1",
            params![sql_text(project), name.map(sql_text)],
            read,
        ),
    }
    .ok()
}

/// A page of callers, or of callees when not `upward`. A row that cannot be
/// read ends the list and keeps what came before.
fn entries(
    db: &Connection,
    symbol: &Symbol,
    upward: bool,
    project: &[u8],
    files: &mut Option<Files<'_>>,
) -> rusqlite::Result<Vec<Entry>> {
    let (own, other) = if upward {
        ("target_id", "source_id")
    } else {
        ("source_id", "target_id")
    };
    let mut statement = db.prepare(&format!(
        "SELECT n.id, n.name, n.qualified_name, n.file_path, e.properties, \
         (SELECT COUNT(*) FROM edges e2 WHERE e2.project=e.project AND \
         e2.{own}=n.id AND e2.type='CALLS') FROM edges e JOIN nodes n ON \
         n.project=e.project AND n.id=e.{other} WHERE e.project=?1 AND \
         e.{own}=?2 AND e.type='CALLS' ORDER BY n.id LIMIT ?3"
    ))?;
    let mut rows =
        statement.query(params![sql_text(project), symbol.id, MAX_ENTRIES])?;
    let mut entries = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let text = |index| column(row, index).map(|text| Text(text.to_vec()));
        let edge: serde_json::Value = column(row, 4)
            .and_then(|edge| serde_json::from_slice(edge).ok())
            .unwrap_or_default();
        let file_path = text(3);
        let line = Some(json_int(&edge, "line")).filter(|&line| line > 0);
        // A caller holds the call in its own file, a callee in the symbol's.
        let file = if upward {
            &file_path
        } else {
            &symbol.file_path
        };
        let site = match (files.as_mut(), file, line) {
            (Some(files), Some(file), Some(line)) => files.guards(&file.0, line),
            _ => None,
        };
        entries.push(Entry {
            id: int(row, 0),
            name: text(1).unwrap_or_else(|| Text(b"?".to_vec())),
            qualified_name: text(2),
            file_path,
            more: int(row, 5),
            line,
            candidates: Some(json_int(&edge, "candidates"))
                .filter(|&candidates| candidates > 1),
            guards_unavailable: site.is_none(),
            site: site.unwrap_or(CallSite {
                guards: Vec::new(),
                in_loop: false,
            }),
        });
    }
    Ok(entries)
}

/// The callers of a symbol, or its callees when not `upward`, each with the
/// guards around its call. `None` when the symbol does not exist.
pub(super) fn why_json(
    store: Store,
    project: &[u8],
    selector: &Selector<'_>,
    upward: bool,
) -> Option<Vec<u8>> {
    let db = store.db()?;
    let symbol = symbol(&db, project, selector)?;
    let root = project_root(&db, project);
    let name = CString::new(project).ok()?;
    let mut files = root.as_deref().map(|root| Files {
        root,
        project: &name,
        parsed: Vec::new(),
    });
    let own = if upward { "target_id" } else { "source_id" };
    let total = db
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM edges WHERE project=?1 AND {own}=?2 \
                 AND type='CALLS'"
            ),
            params![sql_text(project), symbol.id],
            |row| Ok(int(row, 0)),
        )
        .unwrap_or(0);
    let entries =
        entries(&db, &symbol, upward, project, &mut files).unwrap_or_default();
    json(&Why {
        symbol,
        direction: if upward { "up" } else { "down" },
        total,
        guards_unavailable: entries
            .iter()
            .filter(|entry| entry.guards_unavailable)
            .count(),
        entries,
        sources_readable: files.is_some(),
    })
}

/// The guards of one explicit call site, for the hops of a trace.
fn callsite_guards_json(
    store: Store,
    project: &[u8],
    path: &[u8],
    line: i32,
) -> Option<Vec<u8>> {
    if line <= 0 {
        return None;
    }
    let root = project_root(&store.db()?, project)?;
    let project = CString::new(project).ok()?;
    let mut files = Files {
        root: &root,
        project: &project,
        parsed: Vec::new(),
    };
    json(&files.guards(path, line)?)
}

// For the exported calls, C passes NULL or an open store it keeps on this
// thread, and NULL or live NUL-terminated strings.

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_why_json(
    store: *mut c_void,
    project: *const c_char,
    node_id: i64,
    qualified_name: *const c_char,
    upward: bool,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        let selector = if node_id >= 0 {
            Selector::Id(node_id)
        } else {
            Selector::QualifiedName(c_bytes(qualified_name))
        };
        why_json(Store::borrow(store)?, c_bytes(project)?, &selector, upward)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_callsite_guards_json(
    store: *mut c_void,
    project: *const c_char,
    path: *const c_char,
    line: c_int,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        callsite_guards_json(
            Store::borrow(store)?,
            c_bytes(project)?,
            c_bytes(path)?,
            line,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_collapse_space_and_mark_a_cut() {
        let text = |source: &str| {
            String::from_utf8(condition_text(source.as_bytes()).0).unwrap()
        };
        for (source, expected) in [
            ("(a\n\t && b )", "a && b "),
            ("  x  ", "x"),
            ("(a) + (b)", "a) + (b"),
            ("()", ""),
            ("(", "("),
            ("", ""),
        ] {
            assert_eq!(text(source), expected, "{source:?}");
        }
        assert_eq!(text(&"a".repeat(155)), "a".repeat(155));
        for source in ["a".repeat(156), "a".repeat(200)] {
            assert_eq!(text(&source), format!("{}…", "a".repeat(156)));
        }
        // A space before the last byte that fits takes one byte more.
        let spaced = format!("{} bc", "a".repeat(155));
        assert_eq!(text(&spaced), format!("{} b…", "a".repeat(155)));
    }

    #[test]
    fn grammar_types_map_to_guard_kinds() {
        for (kind, expected) in [
            ("if_statement", Some("if")),
            ("elif_clause", Some("if")),
            ("else_if_clause", Some("if")),
            ("conditional_expression", Some("ternary")),
            ("case_statement", Some("case")),
            ("switch_statement", Some("switch")),
            ("match_block", Some("switch")),
            ("for_in_statement", Some("loop")),
            ("do_statement", Some("loop")),
            ("except_clause", Some("catch")),
            ("else_clause", None),
            ("block", None),
        ] {
            assert_eq!(guard_kind(kind), expected, "{kind}");
        }
    }
}
