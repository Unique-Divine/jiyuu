use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::panic;

use serde::Serialize;

use super::{
    ListError, ListOptions, ProjectCatalog, ProjectRecord, collect_projects,
};
use crate::{ffi_output, project_response::encode_text};

const EMPTY_HINT: &CStr =
    c"No projects indexed. Call index_repository(repo_path=...) first.";

use crate::projects::catalog::{Catalog as NativeCatalog, NativeRecord};

impl ProjectRecord for NativeRecord {
    fn sort_key(&self) -> (&[u8], &[u8], &[u8]) {
        let (name, root, file) = self.identity();
        (name.to_bytes(), root.to_bytes(), file.to_bytes())
    }
}

impl ProjectCatalog for NativeCatalog {
    type Record = NativeRecord;
    fn next_record(&mut self) -> Result<Option<NativeRecord>, ListError> {
        self.next()
    }
    fn hydrate(
        &mut self,
        row: &mut NativeRecord,
        stats: bool,
    ) -> Result<(), ListError> {
        self.hydrate_row(row, stats)
    }
}
unsafe extern "C" {
    fn cbm_mcp_text_result(text: *const c_char, error: bool) -> *mut c_char;
}

#[derive(Serialize)]
struct ProjectRow<'a> {
    name: Cow<'a, str>,
    root_path: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<Cow<'a, str>>,
    #[serde(flatten)]
    stats: Option<ProjectStats>,
}

#[derive(Serialize)]
struct ProjectStats {
    nodes: c_int,
    edges: c_int,
    size_bytes: i64,
}

#[derive(Serialize)]
struct ProjectList<'a> {
    projects: Vec<ProjectRow<'a>>,
    total: usize,
    offset: c_int,
    limit: c_int,
    returned: usize,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
}

fn project_list_json(
    records: &[NativeRecord],
    total: usize,
    end: usize,
    options: &ListOptions,
) -> Option<CString> {
    let projects = records
        .iter()
        .map(|row| {
            let (name, root_path, _) = row.identity();
            let branch = match row.branch() {
                Some(branch) => Some(encode_text(branch)?),
                None => None,
            };
            Some(ProjectRow {
                name: encode_text(name)?,
                root_path: encode_text(root_path)?,
                branch,
                stats: options.include_stats.then_some(ProjectStats {
                    nodes: row.nodes,
                    edges: row.edges,
                    size_bytes: row.size_bytes,
                }),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let has_more = end < total;
    let response = ProjectList {
        projects,
        total,
        offset: options.offset,
        limit: options.limit,
        returned: records.len(),
        has_more,
        next_offset: has_more.then_some(end),
        hint: (total == 0).then(|| EMPTY_HINT.to_str().expect("ASCII hint")),
    };
    CString::new(serde_json::to_vec(&response).ok()?).ok()
}

fn project_list_tree(
    records: &[NativeRecord],
    total: usize,
    end: usize,
    options: &ListOptions,
) -> Option<CString> {
    use std::fmt::Write;
    let columns: &[&[u8]] = &[
        b"name",
        b"root_path",
        b"branch",
        b"nodes",
        b"edges",
        b"size_bytes",
    ];
    let count = if options.metadata_only {
        2
    } else if options.include_stats {
        6
    } else {
        3
    };
    let numbers: Vec<_> = records
        .iter()
        .map(|r| {
            (count == 6).then(|| {
                [
                    r.nodes.to_string(),
                    r.edges.to_string(),
                    r.size_bytes.to_string(),
                ]
            })
        })
        .collect();
    let mut cells = Vec::with_capacity(count * records.len());
    for (record, stats) in records.iter().zip(&numbers) {
        let (name, root, _) = record.identity();
        cells.extend([Some(name.to_bytes()), Some(root.to_bytes())]);
        if count >= 3 {
            cells.push(Some(record.branch().unwrap_or(c"").to_bytes()));
        }
        if let Some(numbers) = stats {
            cells.extend(numbers.iter().map(|n| Some(n.as_bytes())));
        }
    }
    let mut out = crate::compact::Table {
        key: b"projects",
        rows: records.len() as i32,
        cols: &columns[..count],
        cells: &cells,
        strings: &[true, true, true, false, false, false],
        prefixes: &[false, true, false, false, false, false],
    }
    .output();
    writeln!(
        out,
        "total: {total}\nreturned: {}\nhas_more: {}",
        records.len(),
        end < total
    )
    .ok()?;
    if end < total {
        writeln!(out, "next_offset: {end}").ok()?;
    }
    if total == 0 {
        out.push_str("hint: ");
        crate::compact::text(&mut out, EMPTY_HINT.to_bytes(), false);
        out.push('\n');
    }
    CString::new(out).ok()
}

fn result(payload: &CStr, error: bool) -> *mut c_char {
    // SAFETY: C reads live, initialized bytes and returns a C-owned copy.
    unsafe { cbm_mcp_text_result(ffi_output::c_str(payload), error) }
}

fn list_projects(server: *mut c_void, arguments: &[u8]) -> *mut c_char {
    let options = ListOptions::decode(arguments);
    // SAFETY: The entry point lends its live session through this request.
    let mut catalog = match unsafe { NativeCatalog::open(server) } {
        Ok(catalog) => catalog,
        Err(native_error) => return native_error,
    };
    let records = match collect_projects(&mut catalog, &options) {
        Ok(records) => records,
        Err(error) => {
            let message = match error {
                ListError::Cancelled => {
                    c"list_projects cancelled for this request"
                }
                ListError::Collect => c"out of memory while listing projects",
                ListError::Populate => c"failed to populate project page",
            };
            return result(message, true);
        }
    };

    let total = records.len();
    let page = options.page(total);
    let end = page.end;
    let selected = &records[page];
    let payload = if options.wants_json {
        project_list_json(selected, total, end, &options)
    } else {
        project_list_tree(selected, total, end, &options)
    };
    match payload {
        Some(payload) => result(&payload, false),
        None => result(c"out of memory", true),
    }
}

// SAFETY: C supplies a live request context (or null without cancellation)
// and lends a NUL-terminated argument buffer for the duration of the request.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_list_projects(
    server: *mut c_void,
    args_json: *const c_char,
) -> *mut c_char {
    panic::catch_unwind(|| {
        let arguments = if args_json.is_null() {
            b"{}"
        } else {
            unsafe { CStr::from_ptr(args_json) }.to_bytes()
        };
        list_projects(server, arguments)
    })
    .unwrap_or_else(|_| result(c"out of memory", true))
}
