//! The store reads behind the graph tools, and the rows they return.

use crate::store_api;
use std::ffi::{CStr, CString, c_char, c_int};
use std::{ptr, slice};

use rusqlite::ffi::sqlite3;

use crate::detect_changes::native::Traversal;
use crate::ffi_output::{self, c_str};
use crate::request::{Store, lend, optional, take};

const OK: c_int = 0;
const FAILED: c_int = -1;
const LOG_DEBUG: c_int = 0;
const MAX_CONNECTED: c_int = 10;
const MAX_ERROR: usize = 511;

/// # Safety
/// `data` holds `count` initialized rows that live for `'a`, unless `count`
/// is 0.
unsafe fn view<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    match usize::try_from(count) {
        // SAFETY: The caller supplies the live rows.
        Ok(count) if count > 0 => unsafe { slice::from_raw_parts(data, count) },
        _ => &[],
    }
}

pub(super) fn database(store: &Store<'_>) -> *mut sqlite3 {
    // SAFETY: The guard keeps the store open.
    unsafe { store_api::get_db(store.as_ptr()) }
}

/// The SQL LIKE pattern for a glob.
pub(super) fn glob_to_like(glob: &CStr) -> Option<CString> {
    // SAFETY: C reads the terminated glob and returns an owned string.
    unsafe { take(cbm_glob_to_like(c_str(glob))) }
}

fn pointer(text: Option<&CStr>) -> *const c_char {
    text.map_or(ptr::null(), c_str)
}

/// The filters of one structural search.
#[derive(Default)]
pub(super) struct Filters {
    pub(super) label: Option<CString>,
    pub(super) name_pattern: Option<CString>,
    pub(super) qn_pattern: Option<CString>,
    pub(super) file_pattern: Option<CString>,
    pub(super) relationship: Option<CString>,
    pub(super) kind: Option<CString>,
    pub(super) namespace: Option<CString>,
    pub(super) exclude_entry_points: bool,
    /// -1 for no limit.
    pub(super) min_degree: c_int,
    pub(super) max_degree: c_int,
}

pub(super) use crate::store_pattern_ffi::Params as SearchParams;

pub(super) use crate::store_pattern_ffi::Row as Match;

pub(super) use crate::store_pattern_ffi::Output;
pub(super) struct Matches(Output);

impl std::ops::Deref for Matches {
    type Target = Output;
    fn deref(&self) -> &Output {
        &self.0
    }
}
impl Matches {
    /// What a search for vectors alone reports.
    pub(super) fn none() -> Self {
        Self(Output {
            rows: ptr::null_mut(),
            count: 0,
            total: 0,
        })
    }

    /// Search the graph. A basic search has no degree, edge or resource
    /// filter, so the registered pattern reader can answer it. The error is
    /// the reply text.
    pub(super) fn read(
        store: &Store<'_>,
        project: &CStr,
        filters: &Filters,
        basic: bool,
        include_connected: bool,
        limit: c_int,
        offset: c_int,
    ) -> Result<Self, CString> {
        // SAFETY: Zero is a valid value of every field.
        let mut params: SearchParams = unsafe { std::mem::zeroed() };
        params.project = c_str(project);
        params.label = pointer(filters.label.as_deref());
        params.name = pointer(filters.name_pattern.as_deref());
        params.qn = pointer(filters.qn_pattern.as_deref());
        params.file = pointer(filters.file_pattern.as_deref());
        params.rel = pointer(filters.relationship.as_deref());
        params.kind = pointer(filters.kind.as_deref());
        params.namespace = pointer(filters.namespace.as_deref());
        params.exclude_entry = filters.exclude_entry_points;
        params.connected = include_connected;
        params.min = filters.min_degree;
        params.max = filters.max_degree;
        params.limit = limit;
        params.offset = offset;
        let search = if basic {
            store_api::search_pattern
        } else {
            store_api::search
        };
        let mut matches = Self::none();
        // SAFETY: The filters outlive the call, and C fills the output, which
        // Drop frees.
        let status = unsafe {
            search(
                store.as_ptr(),
                ffi_output::lend(&params),
                ffi_output::lend_mut(&mut matches.0),
            )
        };
        if status == OK {
            return Ok(matches);
        }
        // SAFETY: The store keeps its error text until the next read.
        let detail = unsafe { optional(store_api::error(store.as_ptr())) };
        let mut text = b"search_graph: ".to_vec();
        text.extend(detail.unwrap_or(c"(null)").to_bytes());
        text.truncate(MAX_ERROR);
        Err(CString::new(text).expect("C text has no NUL"))
    }

    pub(super) fn rows(&self) -> &[Match] {
        // SAFETY: C allocated the rows, and Drop frees them.
        unsafe { view(self.rows, self.count) }
    }
}

impl Drop for Matches {
    fn drop(&mut self) {
        // SAFETY: C filled the output, or it is empty.
        unsafe { store_api::search_free(&mut self.0) };
    }
}

/// The names one `relationship` edge away, callers before callees.
pub(super) fn connected(
    store: &Store<'_>,
    node: i64,
    relationship: &CStr,
) -> Vec<CString> {
    let types = [c_str(relationship)];
    let (types, count) = lend(&types);
    let mut names = Vec::new();
    for direction in [c"inbound", c"outbound"] {
        let mut found = Traversal::default();
        // SAFETY: C reads live strings and fills the empty result.
        unsafe {
            store_api::bfs(
                store.as_ptr(),
                node,
                c_str(direction),
                types,
                count,
                1,
                MAX_CONNECTED,
                ffi_output::lend_mut(&mut found.0),
            );
        }
        let rows = found.rows().iter();
        // SAFETY: The result owns the names.
        let found = rows.filter_map(|hop| unsafe { optional(hop.node.name) });
        names.extend(found.map(CStr::to_owned));
    }
    names
}

pub(super) use crate::store_vector_ffi::Row as VectorMatch;

impl VectorMatch {
    /// Qualified name, label and file.
    pub(super) fn texts(&self) -> [&CStr; 3] {
        [self.qualified_name, self.label, self.file_path]
            // SAFETY: C keeps the strings with the row.
            .map(|text| unsafe { optional(text) }.unwrap_or(c""))
    }
}

pub(super) struct VectorMatches {
    rows: *mut VectorMatch,
    count: c_int,
}

impl VectorMatches {
    pub(super) fn none() -> Self {
        Self {
            rows: ptr::null_mut(),
            count: 0,
        }
    }

    /// `None` when the scan failed. A store without vectors has no matches.
    pub(super) fn read(
        store: &Store<'_>,
        project: &CStr,
        keywords: &[CString],
        limit: c_int,
    ) -> Option<Self> {
        let keywords: Vec<_> = keywords.iter().map(|k| c_str(k)).collect();
        let (keywords, keyword_count) = lend(&keywords);
        let mut found = Self::none();
        // SAFETY: The strings outlive the call, and Drop frees the rows.
        let status = unsafe {
            store_api::vector_search(
                store.as_ptr(),
                c_str(project),
                keywords,
                keyword_count,
                limit,
                ffi_output::lend_mut(&mut found.rows),
                ffi_output::lend_mut(&mut found.count),
            )
        };
        (status != FAILED).then_some(found)
    }

    pub(super) fn rows(&self) -> &[VectorMatch] {
        // SAFETY: C allocated the rows, and Drop frees them.
        unsafe { view(self.rows, self.count) }
    }
}

impl Drop for VectorMatches {
    fn drop(&mut self) {
        if self.count > 0 {
            // SAFETY: This guard owns the rows.
            unsafe { store_api::free_vector_results(self.rows, self.count) };
        }
    }
}

/// The length of the qualified name before its last segment. A callable
/// suffix stays with the short name.
///
/// # Safety
/// `qn`, and a non-null `name`, are live terminated strings.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_mcp_sg_qn_prefix_len(
    qn: *const c_char,
    name: *const c_char,
) -> usize {
    // SAFETY: The caller supplies both strings.
    let (qn, base) = unsafe {
        (CStr::from_ptr(qn), cbm_qn_callable_base_len_named(qn, name))
    };
    let base = &qn.to_bytes()[..base];
    base.iter().rposition(|byte| *byte == b'.').unwrap_or(0)
}

/// Log an event with one or two fields.
pub(super) fn log_debug(
    event: &CStr,
    [key, value]: [&CStr; 2],
    more: Option<[&CStr; 2]>,
) {
    // cbm_log stops at the first NULL name.
    let [key2, value2] = more.map_or([ptr::null(); 2], |pair| pair.map(c_str));
    let end = ptr::null::<c_char>();
    // SAFETY: C reads terminated pairs up to the NULL.
    unsafe {
        cbm_log(
            LOG_DEBUG,
            c_str(event),
            c_str(key),
            c_str(value),
            key2,
            value2,
            end,
        );
    }
}

pub(super) fn mark_phase(name: &CStr) {
    // SAFETY: C reads the label during the call.
    unsafe { cbm_mem_phase_mark(c_str(name)) };
}

unsafe extern "C" {
    fn cbm_glob_to_like(glob: *const c_char) -> *mut c_char;
    fn cbm_qn_callable_base_len_named(
        qn: *const c_char,
        name: *const c_char,
    ) -> usize;
    fn cbm_log(level: c_int, event: *const c_char, ...);
    fn cbm_mem_phase_mark(label: *const c_char);
}
