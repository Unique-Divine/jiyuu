//! The C store reads behind the graph tools, and the rows they return.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

use rusqlite::ffi::sqlite3;

use crate::detect_changes::native::Traversal;
use crate::ffi_output::{self, c_str};
use crate::mcp_impact_graph::Node;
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
    unsafe { cbm_store_get_db(store.as_ptr()) }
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

/// Mirrors cbm_search_params_t.
#[repr(C)]
struct SearchParams {
    project: *const c_char,
    label: *const c_char,
    name_pattern: *const c_char,
    qn_pattern: *const c_char,
    file_pattern: *const c_char,
    relationship: *const c_char,
    direction: *const c_char,
    min_degree: c_int,
    max_degree: c_int,
    limit: c_int,
    offset: c_int,
    exclude_entry_points: bool,
    include_connected: bool,
    sort_by: *const c_char,
    case_sensitive: bool,
    exclude_labels: *const c_void,
    kind: *const c_char,
    namespace: *const c_char,
}

/// Mirrors cbm_search_result_t.
#[repr(C)]
pub(super) struct Match {
    pub(super) node: Node,
    pub(super) in_degree: c_int,
    pub(super) out_degree: c_int,
    connected_names: *const c_void,
    connected_count: c_int,
}

/// Mirrors cbm_search_output_t.
#[repr(C)]
pub(super) struct Matches {
    rows: *const Match,
    count: c_int,
    pub(super) total: c_int,
}

impl Matches {
    /// What a search for vectors alone reports.
    pub(super) fn none() -> Self {
        Self {
            rows: ptr::null(),
            count: 0,
            total: 0,
        }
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
        params.name_pattern = pointer(filters.name_pattern.as_deref());
        params.qn_pattern = pointer(filters.qn_pattern.as_deref());
        params.file_pattern = pointer(filters.file_pattern.as_deref());
        params.relationship = pointer(filters.relationship.as_deref());
        params.kind = pointer(filters.kind.as_deref());
        params.namespace = pointer(filters.namespace.as_deref());
        params.exclude_entry_points = filters.exclude_entry_points;
        params.include_connected = include_connected;
        params.min_degree = filters.min_degree;
        params.max_degree = filters.max_degree;
        params.limit = limit;
        params.offset = offset;
        let search = if basic {
            cbm_store_search_pattern
        } else {
            cbm_store_search
        };
        let mut matches = Self::none();
        // SAFETY: The filters outlive the call, and C fills the output, which
        // Drop frees.
        let status = unsafe {
            search(
                store.as_ptr(),
                ffi_output::lend(&params),
                ffi_output::lend_mut(&mut matches),
            )
        };
        if status == OK {
            return Ok(matches);
        }
        // SAFETY: The store keeps its error text until the next read.
        let detail = unsafe { optional(cbm_store_error(store.as_ptr())) };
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
        unsafe { cbm_store_search_free(ffi_output::lend_mut(self)) };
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
            cbm_store_bfs(
                store.as_ptr(),
                node,
                c_str(direction),
                types,
                count,
                1,
                MAX_CONNECTED,
                ffi_output::lend_mut(&mut found),
            );
        }
        let rows = found.rows().iter();
        // SAFETY: The result owns the names.
        let found = rows.filter_map(|hop| unsafe { optional(hop.node.name) });
        names.extend(found.map(CStr::to_owned));
    }
    names
}

/// Mirrors cbm_vector_result_t.
#[repr(C)]
pub(super) struct VectorMatch {
    node: i64,
    name: *const c_char,
    qualified_name: *const c_char,
    file_path: *const c_char,
    label: *const c_char,
    pub(super) score: f64,
}

impl VectorMatch {
    /// Qualified name, label and file.
    pub(super) fn texts(&self) -> [&CStr; 3] {
        [self.qualified_name, self.label, self.file_path]
            // SAFETY: C keeps the strings with the row.
            .map(|text| unsafe { optional(text) }.unwrap_or(c""))
    }
}

pub(super) struct VectorMatches {
    rows: *const VectorMatch,
    count: c_int,
}

impl VectorMatches {
    pub(super) fn none() -> Self {
        Self {
            rows: ptr::null(),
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
            cbm_store_vector_search(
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
            unsafe { cbm_store_free_vector_results(self.rows, self.count) };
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

// Keep in sync with the graph query ABI assertions in tests/test_mcp.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<SearchParams>() == 120);
    assert!(offset_of!(SearchParams, min_degree) == 56);
    assert!(offset_of!(SearchParams, exclude_entry_points) == 72);
    assert!(offset_of!(SearchParams, kind) == 104);
    assert!(size_of::<Match>() == 88);
    assert!(offset_of!(Match, in_degree) == 64);
    assert!(size_of::<Matches>() == 16);
    assert!(offset_of!(Matches, total) == 12);
    assert!(size_of::<Traversal>() == 96);
    assert!(size_of::<VectorMatch>() == 48);
    assert!(offset_of!(VectorMatch, score) == 40);
};

unsafe extern "C" {
    fn cbm_store_get_db(store: *mut c_void) -> *mut sqlite3;
    fn cbm_glob_to_like(glob: *const c_char) -> *mut c_char;
    fn cbm_store_search(
        store: *mut c_void,
        params: *const SearchParams,
        out: *mut Matches,
    ) -> c_int;
    fn cbm_store_search_pattern(
        store: *mut c_void,
        params: *const SearchParams,
        out: *mut Matches,
    ) -> c_int;
    fn cbm_store_search_free(out: *mut Matches);
    fn cbm_store_error(store: *mut c_void) -> *const c_char;
    fn cbm_store_bfs(
        store: *mut c_void,
        start: i64,
        direction: *const c_char,
        types: *const *const c_char,
        type_count: c_int,
        max_depth: c_int,
        max_results: c_int,
        out: *mut Traversal,
    ) -> c_int;
    fn cbm_store_vector_search(
        store: *mut c_void,
        project: *const c_char,
        keywords: *const *const c_char,
        keyword_count: c_int,
        limit: c_int,
        out: *mut *const VectorMatch,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_free_vector_results(rows: *const VectorMatch, count: c_int);
    fn cbm_qn_callable_base_len_named(
        qn: *const c_char,
        name: *const c_char,
    ) -> usize;
    fn cbm_log(level: c_int, event: *const c_char, ...);
    fn cbm_mem_phase_mark(label: *const c_char);
}
