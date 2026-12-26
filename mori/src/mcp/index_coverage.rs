//! Tool check_index_coverage, and whether a file still has the indexed bytes.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::{ptr, slice};

use serde::Serialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::ffi_output::{self, c_str, lend_mut};
use crate::path_verdict::{Evidence, Gap, Rejected, normalize_path};
use crate::project_response::text;
use crate::request::project::read_file;
use crate::request::{
    Arguments, Reply, Request, Store, native, optional, serve, string,
};

const OK: c_int = 0;
const NOT_FOUND: c_int = -2;
const MAX_PATHS: usize = 128;
const MAX_SCOPES: usize = 32;
const MAX_SCOPE_LIMIT: i32 = 1_000;
/// Ranges per row, the most that the indexer records.
const MAX_RANGES: usize = 256;
const PATH_CAPACITY: usize = 4096;
const GENERATION_CAPACITY: usize = 96;
const SHA256_HEX: usize = 64;

/// `cbm_project_t`, filled by the store.
#[repr(C)]
pub(crate) struct Project {
    name: *const c_char,
    indexed_at: *const c_char,
    root_path: *const c_char,
}

impl Project {
    pub(crate) fn read(store: &Store<'_>, project: &CStr) -> Option<Self> {
        let mut out = Self {
            name: ptr::null(),
            indexed_at: ptr::null(),
            root_path: ptr::null(),
        };
        // SAFETY: C reads the live store and fills the record on success.
        // Drop releases whatever it wrote.
        unsafe {
            cbm_mcp_read_project_metadata(
                store.as_ptr(),
                c_str(project),
                lend_mut(&mut out),
            )
        }
        .then_some(out)
    }

    pub(crate) fn indexed_at(&self) -> Option<&CStr> {
        // SAFETY: The record owns its strings.
        unsafe { optional(self.indexed_at) }
    }

    pub(crate) fn root_path(&self) -> Option<&CStr> {
        // SAFETY: The record owns its strings.
        unsafe { optional(self.root_path) }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        // SAFETY: C allocated the strings, and free accepts NULL.
        unsafe { cbm_project_free_fields(self) };
    }
}

/// `cbm_coverage_meta_t`.
#[repr(C)]
struct NativeMeta {
    project: *const c_char,
    generation: *const c_char,
    index_mode: *const c_char,
    recorded_at: *const c_char,
    recording_status: *const c_char,
    ignored_files_stored: c_int,
    ignored_files_total: c_int,
    coverage_version: c_int,
    hash_records_complete: bool,
    unresolved_calls_complete: bool,
    indexed_checkout_sha: *const c_char,
}

/// How completely one index run recorded its gaps.
pub(crate) struct Meta(NativeMeta);

impl Meta {
    pub(crate) fn read(store: &Store<'_>, project: &CStr) -> Option<Self> {
        // SAFETY: Zero is a valid empty value of every field. C fills the
        // record on success, and Drop then releases it.
        unsafe {
            let mut meta: NativeMeta = std::mem::zeroed();
            (cbm_store_coverage_meta_get(
                store.as_ptr(),
                c_str(project),
                lend_mut(&mut meta),
            ) == OK)
                .then_some(Self(meta))
        }
    }

    pub(crate) fn generation(&self) -> Option<&CStr> {
        // SAFETY: The record owns its strings.
        unsafe { optional(self.0.generation) }
    }

    pub(crate) fn checkout_sha(&self) -> Option<&CStr> {
        // SAFETY: The record owns its strings.
        unsafe { optional(self.0.indexed_checkout_sha) }
            .filter(|sha| !sha.is_empty())
    }

    pub(crate) fn ignored_files(&self) -> c_int {
        self.0.ignored_files_total
    }

    /// Whether the gaps belong to the index run at `indexed_at`.
    pub(crate) fn describes(&self, indexed_at: Option<&CStr>) -> bool {
        self.generation()
            .is_some_and(|generation| indexed_at == Some(generation))
    }
}

impl Drop for Meta {
    fn drop(&mut self) {
        // SAFETY: C allocated the strings of this record.
        unsafe { cbm_store_coverage_meta_clear(&mut self.0) };
    }
}

/// `cbm_coverage_row_t`.
#[repr(C)]
pub(crate) struct Row {
    path: *const c_char,
    kind: *const c_char,
    detail: *const c_char,
}

impl Row {
    pub(crate) fn path(&self) -> &CStr {
        // SAFETY: The row list owns the string.
        unsafe { optional(self.path) }.unwrap_or(c"")
    }

    pub(crate) fn kind(&self) -> &CStr {
        // SAFETY: The row list owns the string.
        unsafe { optional(self.kind) }.unwrap_or(c"")
    }

    pub(crate) fn detail(&self) -> &CStr {
        // SAFETY: The row list owns the string.
        unsafe { optional(self.detail) }.unwrap_or(c"")
    }
}

/// Rows that the store allocated.
pub(crate) struct Rows {
    data: *mut Row,
    count: c_int,
}

impl Rows {
    /// The rows that `query` returns, and whether it could answer.
    fn read(
        query: impl FnOnce(*mut *mut Row, *mut c_int) -> c_int,
    ) -> (Self, bool) {
        let mut rows = Self {
            data: ptr::null_mut(),
            count: 0,
        };
        let status = query(&mut rows.data, &mut rows.count);
        let known = matches!(status, OK | NOT_FOUND);
        if !known {
            rows.count = 0;
        }
        (rows, known)
    }

    pub(crate) fn all(store: &Store<'_>, project: &CStr) -> Self {
        Self::of_project(store, project).0
    }

    /// `None` when the store cannot tell.
    pub(crate) fn checked(store: &Store<'_>, project: &CStr) -> Option<Self> {
        let (rows, known) = Self::of_project(store, project);
        known.then_some(rows)
    }

    fn of_project(store: &Store<'_>, project: &CStr) -> (Self, bool) {
        // SAFETY: The store is live, and Drop releases the rows.
        Self::read(|rows, count| unsafe {
            cbm_store_coverage_get(store.as_ptr(), c_str(project), rows, count)
        })
    }

    pub(crate) fn get(&self) -> &[Row] {
        match usize::try_from(self.count) {
            // SAFETY: C returned this many live rows.
            Ok(count) if count > 0 && !self.data.is_null() => unsafe {
                slice::from_raw_parts(self.data, count)
            },
            _ => &[],
        }
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        // SAFETY: C allocated the rows, and accepts NULL.
        unsafe { cbm_store_free_coverage(self.data, self.count) };
    }
}

/// `strtol` in base 10: the number and the bytes after it.
fn leading_integer(text: &[u8]) -> Option<(i64, &[u8])> {
    let space = |byte: &u8| matches!(byte, b' ' | b'\t'..=b'\r');
    let start = text.iter().take_while(|byte| space(byte)).count();
    let digits = &text[start..];
    let (negative, digits) = match digits {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, digits),
    };
    let length = digits.iter().take_while(|b| b.is_ascii_digit()).count();
    if length == 0 {
        return None;
    }
    let value = digits[..length].iter().fold(0_i64, |value, digit| {
        let digit = i64::from(digit - b'0');
        let digit = if negative { -digit } else { digit };
        value.saturating_mul(10).saturating_add(digit)
    });
    Some((value, &digits[length..]))
}

/// The number after the first `-`, read as `atoi` reads it.
pub(crate) fn range_end(detail: &CStr) -> i32 {
    let detail = detail.to_bytes();
    detail
        .iter()
        .position(|&byte| byte == b'-')
        .and_then(|dash| leading_integer(&detail[dash + 1..]))
        .map_or(0, |(end, _)| end as i32)
}

#[derive(Debug, PartialEq, Serialize)]
struct Range {
    start: i64,
    end: i64,
}

/// Read "start-end,start,...[,+N]". The flag says that ranges are missing:
/// the indexer dropped N of them, or this reader stopped at its own limit.
fn ranges(detail: &[u8]) -> (Vec<Range>, bool) {
    let lines = 1..=i64::from(i32::MAX);
    let mut found = Vec::new();
    let mut rest = detail;
    while !rest.is_empty() && found.len() < MAX_RANGES {
        let skipped =
            rest.iter().take_while(|b| matches!(b, b' ' | b',')).count();
        rest = &rest[skipped..];
        match rest.first() {
            Some(b'+') => return (found, true),
            Some(byte) if byte.is_ascii_digit() => {}
            _ => break,
        }
        let Some((start, after)) =
            leading_integer(rest).filter(|(start, _)| lines.contains(start))
        else {
            break;
        };
        rest = after;
        let mut end = start;
        if let Some(after) = rest.strip_prefix(b"-") {
            let Some((last, after)) = leading_integer(after)
                .filter(|(last, _)| (start..=*lines.end()).contains(last))
            else {
                break;
            };
            end = last;
            rest = after;
        }
        found.push(Range { start, end });
        let spaces = rest.iter().take_while(|&&byte| byte == b' ').count();
        rest = &rest[spaces..];
        if rest.first().is_some_and(|&byte| byte != b',') {
            break;
        }
    }
    let clipped = found.len() == MAX_RANGES && !rest.is_empty();
    (found, clipped)
}

#[derive(Serialize)]
struct RowBody {
    path: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    r#match: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ranges: Vec<Range>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    ranges_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl RowBody {
    fn new(row: &Row, requested: Option<&CStr>, full: bool) -> Self {
        let (ranges, ranges_truncated) = match row.kind().to_bytes() {
            b"parse_partial" | b"parse_unusable" => {
                ranges(row.detail().to_bytes())
            }
            _ => (Vec::new(), false),
        };
        Self {
            path: text(row.path()),
            kind: text(row.kind()),
            r#match: requested.map(|path| {
                if row.path() == path {
                    "exact"
                } else {
                    "ancestor"
                }
            }),
            // The ranges say all that such a detail says.
            detail: (full || ranges.is_empty()).then(|| text(row.detail())),
            ranges,
            ranges_truncated,
        }
    }
}

/// `cbm_path_info_t`.
#[repr(C)]
#[derive(Default)]
struct PathInfo {
    is_regular: bool,
    is_directory: bool,
    is_symlink: bool,
    size: i64,
    mtime_ns: i64,
}

/// `cbm_file_hash_t`.
#[repr(C)]
struct FileHash {
    project: *const c_char,
    path: *const c_char,
    sha256: *const c_char,
    mtime_ns: i64,
    size: i64,
}

struct Freshness {
    verdict: &'static CStr,
    /// The verdict compares the file's bytes, not only its time and size.
    verified: bool,
    /// The file's bytes, when the caller asked for them and they were read.
    bytes: Option<Vec<u8>>,
}

impl Freshness {
    fn unread(verdict: &'static CStr) -> Self {
        Self {
            verdict,
            verified: false,
            bytes: None,
        }
    }

    fn outside(&self) -> bool {
        self.verdict == c"outside_project"
    }

    /// Whether the bytes on disk are the bytes that were indexed. A match of
    /// time and size alone is not proof: a copy can preserve both.
    fn current(&self) -> bool {
        self.verified && is_match(self.verdict)
    }

    /// Compare one file with what the indexer recorded. `capture` reads the
    /// file once and returns those bytes, so that a caller serves exactly the
    /// bytes that the verdict is about.
    ///
    /// # Safety
    /// `store` is a live store.
    unsafe fn read(
        store: *mut c_void,
        project: &CStr,
        root: Option<&CStr>,
        path: &CStr,
        capture: bool,
    ) -> Self {
        let Some(root) = root.filter(|root| !root.is_empty()) else {
            return Self::unread(c"unavailable");
        };
        let mut absolute = root.to_bytes().to_vec();
        if !absolute.ends_with(b"/") {
            absolute.push(b'/');
        }
        absolute.extend(path.to_bytes());
        if absolute.len() >= PATH_CAPACITY {
            return Self::unread(c"unavailable");
        }
        let absolute = CString::new(absolute).expect("neither part has a NUL");
        // The indexer records the time from this function, which keeps the
        // full resolution on every platform.
        let mut info = PathInfo::default();
        // SAFETY: Both paths are terminated, and C fills the output.
        unsafe {
            if cbm_path_info_utf8(c_str(&absolute), lend_mut(&mut info)) != 0 {
                return Self::unread(c"missing");
            }
            if !cbm_path_within_root(c_str(root), c_str(&absolute)) {
                return Self::unread(c"outside_project");
            }
        }

        // SAFETY: Zero is a valid empty record. The caller supplies a live
        // store, and the record is released after its hash is copied.
        let (recorded, same_metadata) = unsafe {
            let mut hash: FileHash = std::mem::zeroed();
            match cbm_store_get_file_hash(
                store,
                c_str(project),
                c_str(path),
                lend_mut(&mut hash),
            ) {
                OK => {}
                NOT_FOUND => return Self::unread(c"not_tracked"),
                _ => return Self::unread(c"unavailable"),
            }
            let recorded = optional(hash.sha256)
                .map(CStr::to_bytes)
                .filter(|sha| is_sha256(sha))
                .map(<[u8]>::to_vec);
            let same = hash.mtime_ns == info.mtime_ns && hash.size == info.size;
            cbm_store_clear_file_hash(&mut hash);
            (recorded, same)
        };

        let mut bytes = None;
        let mut current = None;
        if capture || recorded.is_some() {
            let mut captured = Vec::new();
            let mut sha = Sha256::new();
            let complete = read_file(&absolute, |chunk| {
                sha.update(chunk);
                if capture {
                    captured.extend_from_slice(chunk);
                }
            });
            if complete {
                current = Some(sha.finalize());
                bytes = capture.then_some(captured);
            }
        }
        let same_bytes = recorded.zip(current).map(|(recorded, current)| {
            let mut hex = String::with_capacity(SHA256_HEX);
            for byte in current {
                write!(hex, "{byte:02x}").expect("write to a string");
            }
            hex.as_bytes() == recorded
        });
        Self {
            verdict: match (same_metadata, same_bytes) {
                (true, None | Some(true)) => c"metadata_match",
                (true, Some(false)) => c"content_changed",
                (false, Some(true)) => c"content_match",
                (false, None | Some(false)) => c"metadata_changed",
            },
            verified: same_bytes.is_some(),
            bytes,
        }
    }
}

fn is_match(verdict: &CStr) -> bool {
    verdict == c"metadata_match" || verdict == c"content_match"
}

fn is_sha256(text: &[u8]) -> bool {
    text.len() == SHA256_HEX
        && text.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Serialize)]
struct MetaBody {
    generation: String,
    index_mode: String,
    recorded_at: String,
    recording_status: String,
    ignored_files_stored: c_int,
    ignored_files_total: c_int,
    hash_records_complete: bool,
    unresolved_calls_complete: bool,
    coverage_version: c_int,
    generation_matches: bool,
    /// Changes with every index run and publication. `generation` names the
    /// run that recorded the gaps, which an incremental run keeps.
    store_generation: String,
}

fn store_generation(store: &Store<'_>) -> String {
    let mut buffer: [c_char; GENERATION_CAPACITY] = [0; GENERATION_CAPACITY];
    // SAFETY: C terminates the text within the buffer.
    unsafe {
        if cbm_store_generation(
            store.as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
        ) != OK
        {
            return String::new();
        }
        text(CStr::from_ptr(buffer.as_ptr()))
    }
}

#[derive(Serialize)]
struct PathBody {
    requested_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage_lookup: Option<&'static str>,
    status: &'static str,
    freshness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_verified: Option<bool>,
    recommended_action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Vec<RowBody>>,
}

#[derive(Serialize)]
struct ScopeBody {
    requested_scope: String,
    #[serde(flatten)]
    entries: Option<ScopeEntries>,
    status: &'static str,
}

#[derive(Serialize)]
struct ScopeEntries {
    scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage_lookup: Option<&'static str>,
    total: usize,
    returned: usize,
    truncated: bool,
    entries: Vec<RowBody>,
}

#[derive(Serialize)]
struct Body {
    project: String,
    signal: &'static str,
    indexed_at: String,
    metadata: MetaBody,
    paths: Vec<PathBody>,
    path_total: usize,
    path_returned: usize,
    path_has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_next_offset: Option<usize>,
    scopes: Vec<ScopeBody>,
    scope_total: usize,
    scope_returned: usize,
    scope_truncated: bool,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    caveat: &'static str,
}

const CAVEAT: &str = "Best-effort signal only. No recorded issue does not prove graph or source completeness; read flagged source and qualify claims when metadata is changed or unavailable.";

/// An array argument. `Err` when it is there with another type.
fn array<'a>(
    arguments: &Arguments<'a>,
    key: &str,
) -> Result<Vec<&'a RawValue>, ()> {
    arguments.get(key).map_or(Ok(Vec::new()), |value| {
        serde_json::from_str(value.get()).map_err(|_| ())
    })
}

/// One item of a list argument and its normal form. An item that is not a
/// string shows as empty.
fn requested(
    item: &RawValue,
    allow_root: bool,
) -> (String, Result<CString, Rejected>) {
    let Some(input) = string(item).map(|input| native(&input)) else {
        return (String::new(), Err(Rejected::Invalid));
    };
    let path = normalize_path(input.to_bytes(), allow_root, PATH_CAPACITY)
        .map(|path| CString::new(path).expect("the input has no NUL"));
    (text(&input), path)
}

fn rejection(reason: &Rejected) -> &'static str {
    match reason {
        Rejected::Outside => "outside_project",
        Rejected::Invalid => "invalid_path",
    }
}

struct Lookup<'a> {
    store: &'a Store<'a>,
    project: &'a CStr,
    record: Option<&'a Project>,
    meta: Option<&'a Meta>,
    recording_status: &'a CStr,
    generation_matches: bool,
    full: bool,
}

impl Lookup<'_> {
    fn path(&self, item: &RawValue) -> PathBody {
        let (requested_path, path) = requested(item, false);
        let path = match path {
            Ok(path) => path,
            Err(reason) => {
                return PathBody {
                    requested_path,
                    path: None,
                    coverage_lookup: None,
                    status: rejection(&reason),
                    freshness: "unavailable".to_owned(),
                    content_verified: None,
                    recommended_action: "use_project_relative_path",
                    coverage: None,
                };
            }
        };
        // SAFETY: The store is live, and the guard releases the rows.
        let (rows, lookup_ok) = Rows::read(|rows, count| unsafe {
            cbm_store_coverage_get_path(
                self.store.as_ptr(),
                c_str(self.project),
                c_str(&path),
                rows,
                count,
            )
        });
        // SAFETY: The store is live.
        let freshness = unsafe {
            Freshness::read(
                self.store.as_ptr(),
                self.project,
                self.record.and_then(Project::root_path),
                &path,
                false,
            )
        };
        let current = freshness.current();
        let gaps: Vec<Gap<'_>> = rows
            .get()
            .iter()
            .map(|row| (row.path().to_bytes(), row.kind().to_bytes()))
            .collect();
        let status = Evidence {
            gaps: &gaps,
            path: path.to_bytes(),
            recording_status: self.recording_status.to_bytes(),
            outside: freshness.outside(),
            lookup_ok,
            generation_matches: self.generation_matches,
            exact_path_verified: current
                && self.meta.is_some_and(|meta| meta.0.hash_records_complete),
        }
        .status();
        PathBody {
            requested_path,
            path: Some(text(&path)),
            coverage_lookup: (!lookup_ok).then_some("error"),
            status: status.text(),
            freshness: text(freshness.verdict),
            content_verified: Some(freshness.verified),
            recommended_action: status.recommendation(current),
            coverage: Some(
                rows.get()
                    .iter()
                    .map(|row| RowBody::new(row, Some(&path), self.full))
                    .collect(),
            ),
        }
    }

    /// `offset` and `limit` page through the rows of all scopes together, and
    /// `seen` counts those of the scopes before this one.
    fn scope(
        &self,
        item: &RawValue,
        seen: usize,
        offset: usize,
        limit: usize,
    ) -> ScopeBody {
        let (requested_scope, scope) = requested(item, true);
        let scope = match scope {
            Ok(scope) => scope,
            Err(reason) => {
                return ScopeBody {
                    requested_scope,
                    entries: None,
                    status: rejection(&reason),
                };
            }
        };
        // SAFETY: The store is live, and the guard releases the rows.
        let (rows, lookup_ok) = Rows::read(|rows, count| unsafe {
            cbm_store_coverage_get_scope(
                self.store.as_ptr(),
                c_str(self.project),
                c_str(&scope),
                rows,
                count,
            )
        });
        let rows = rows.get();
        let end = (offset + limit).saturating_sub(seen);
        let page: Vec<_> = rows
            .iter()
            .take(end)
            .skip(offset.saturating_sub(seen))
            .map(|row| RowBody::new(row, None, self.full))
            .collect();
        let status = if !lookup_ok || !self.generation_matches {
            "coverage_unavailable"
        } else if !rows.is_empty() {
            "known_gaps"
        } else if self.recording_status == c"complete" {
            "no_recorded_issue"
        } else {
            "coverage_unavailable"
        };
        ScopeBody {
            requested_scope,
            entries: Some(ScopeEntries {
                scope: text(if scope.is_empty() { c"." } else { &scope }),
                coverage_lookup: (!lookup_ok).then_some("error"),
                total: rows.len(),
                returned: page.len(),
                truncated: page.len() < rows.len(),
                entries: page,
            }),
            status,
        }
    }
}

fn check(request: &Request<'_>) -> Result<Reply, Reply> {
    let project = request.required_project()?;
    let store = request.unverified_store(&project)?;
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let (Ok(paths), Ok(scopes)) =
        (array(&arguments, "paths"), array(&arguments, "scopes"))
    else {
        return Err(missing_lists());
    };
    if (paths.is_empty() && scopes.is_empty())
        || paths.len() > MAX_PATHS
        || scopes.len() > MAX_SCOPES
    {
        return Err(missing_lists());
    }
    let page = |limit, offset, maximum| {
        (
            arguments.int(limit, 20).clamp(1, maximum) as usize,
            arguments.int(offset, 0).max(0) as usize,
        )
    };
    let (path_limit, path_offset) =
        page("path_limit", "path_offset", MAX_PATHS as i32);
    let (scope_limit, scope_offset) =
        page("scope_limit", "scope_offset", MAX_SCOPE_LIMIT);

    let record = Project::read(&store, &project);
    let meta = Meta::read(&store, &project);
    let indexed_at = record.as_ref().and_then(Project::indexed_at);
    let generation_matches =
        meta.as_ref().is_some_and(|meta| meta.describes(indexed_at));
    let numbers = meta.as_ref().map(|meta| &meta.0);
    let field = |read: fn(&NativeMeta) -> *const c_char, default| {
        // SAFETY: The record owns its strings, and it lives until the reply.
        numbers
            .and_then(|meta| unsafe { optional(read(meta)) })
            .unwrap_or(default)
    };
    let recording_status = field(|meta| meta.recording_status, c"unknown");
    let lookup = Lookup {
        store: &store,
        project: &project,
        record: record.as_ref(),
        meta: meta.as_ref(),
        recording_status,
        generation_matches,
        full: arguments.string("diagnostics").as_deref() == Some(c"full"),
    };
    let metadata = MetaBody {
        generation: text(field(|meta| meta.generation, c"")),
        index_mode: text(field(|meta| meta.index_mode, c"unknown")),
        recorded_at: text(field(|meta| meta.recorded_at, c"")),
        recording_status: text(recording_status),
        ignored_files_stored: numbers
            .map_or(0, |meta| meta.ignored_files_stored),
        ignored_files_total: numbers.map_or(0, |meta| meta.ignored_files_total),
        hash_records_complete: numbers
            .is_some_and(|meta| meta.hash_records_complete),
        unresolved_calls_complete: numbers
            .is_some_and(|meta| meta.unresolved_calls_complete),
        coverage_version: numbers.map_or(0, |meta| meta.coverage_version),
        generation_matches,
        store_generation: store_generation(&store),
    };

    let path_bodies: Vec<_> = paths
        .iter()
        .skip(path_offset)
        .take(path_limit)
        .map(|item| lookup.path(item))
        .collect();
    let path_end = path_offset + path_bodies.len();

    let mut scope_total = 0;
    let mut scope_returned = 0;
    let mut scope_bodies = Vec::new();
    for item in scopes {
        let body = lookup.scope(item, scope_total, scope_offset, scope_limit);
        if let Some(entries) = &body.entries {
            scope_total += entries.total;
            scope_returned += entries.returned;
        }
        scope_bodies.push(body);
    }
    let scope_end = scope_offset + scope_returned;

    Ok(request.formatted(&Body {
        project: text(&project),
        signal: "best_effort",
        indexed_at: indexed_at.map(text).unwrap_or_default(),
        metadata,
        path_total: paths.len(),
        path_returned: path_bodies.len(),
        path_has_more: path_end < paths.len(),
        path_next_offset: (path_end < paths.len()).then_some(path_end),
        paths: path_bodies,
        scopes: scope_bodies,
        scope_total,
        scope_returned,
        scope_truncated: scope_returned < scope_total,
        has_more: scope_end < scope_total,
        next_offset: (scope_end < scope_total).then_some(scope_end),
        caveat: CAVEAT,
    }))
}

fn missing_lists() -> Reply {
    Reply::error(
        c"paths or scopes is required (arrays; max 128 paths and 32 scopes)",
    )
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_check_index_coverage(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe {
        serve(
            server,
            arguments,
            c"check_index_coverage failed",
            |request| check(request).unwrap_or_else(|reply| reply),
        )
    }
}

/// The normal form of a path that a read tool was given.
///
/// # Safety
/// `path` is NULL or terminated, and `normalized` is NULL or holds
/// `capacity` writable bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_normalize_read_path(
    path: *const c_char,
    normalized: *mut c_char,
    capacity: usize,
) -> bool {
    // SAFETY: The caller supplies a terminated string or NULL.
    let Some(path) = (unsafe { optional(path) }) else {
        return false;
    };
    if normalized.is_null() {
        return false;
    }
    let Ok(path) = normalize_path(path.to_bytes(), false, capacity) else {
        return false;
    };
    let path = CString::new(path).expect("the input has no NUL");
    let bytes = path.as_bytes_with_nul();
    // SAFETY: A normal form is no longer than its input, which is shorter
    // than the capacity.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), normalized.cast(), bytes.len());
        ffi_output::written(normalized, bytes.len());
    }
    true
}

/// Whether a verdict of `cbm_mcp_coverage_path_freshness_capture` says that
/// the file has the indexed bytes.
///
/// # Safety
/// `freshness` is NULL or terminated.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_coverage_freshness_current(
    freshness: *const c_char,
    verified: bool,
) -> bool {
    // SAFETY: The caller supplies a terminated string or NULL.
    verified && unsafe { optional(freshness) }.is_some_and(is_match)
}

/// `cbm_sb_t`.
#[repr(C)]
struct Buffer {
    data: *mut c_char,
    length: usize,
    capacity: usize,
    out_of_memory: bool,
}

/// The freshness of one file for a tool that serves its bytes. The verdict is
/// about the bytes in `captured`, which the caller releases.
///
/// # Safety
/// The store is live, the strings are NULL or terminated, and the outputs are
/// writable. `captured` and `captured_ok` are both NULL or both set.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_coverage_path_freshness_capture(
    store: *mut c_void,
    project: *const c_char,
    root_path: *const c_char,
    path: *const c_char,
    outside: *mut bool,
    content_verified: *mut bool,
    captured: *mut Buffer,
    captured_ok: *mut bool,
) -> *const c_char {
    // SAFETY: The caller supplies live inputs and writable outputs.
    unsafe {
        let freshness = Freshness::read(
            store,
            optional(project).unwrap_or(c""),
            optional(root_path),
            optional(path).unwrap_or(c""),
            !captured.is_null(),
        );
        ffi_output::write(outside, freshness.outside());
        ffi_output::write(content_verified, freshness.verified);
        if !captured.is_null() {
            cbm_sb_init(captured);
            let mut complete = false;
            if let Some(bytes) = &freshness.bytes {
                ffi_output::bytes(bytes);
                cbm_sb_append_n(captured, bytes.as_ptr().cast(), bytes.len());
                complete = !(*captured).out_of_memory;
                if !complete {
                    cbm_sb_free(captured);
                }
            }
            ffi_output::write(captured_ok, complete);
        }
        c_str(freshness.verdict)
    }
}

// Keep in sync with the assertions in tests/test_mcp.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};

    assert!(size_of::<Project>() == 24);
    assert!(size_of::<NativeMeta>() == 64);
    assert!(offset_of!(NativeMeta, indexed_checkout_sha) == 56);
    assert!(size_of::<Row>() == 24);
    assert!(size_of::<PathInfo>() == 24);
    assert!(size_of::<FileHash>() == 40);
    assert!(size_of::<Buffer>() == 32);
};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_read_project_metadata(
        store: *mut c_void,
        project: *const c_char,
        out: *mut Project,
    ) -> bool;
    fn cbm_project_free_fields(project: *mut Project);
    fn cbm_store_coverage_meta_get(
        store: *mut c_void,
        project: *const c_char,
        out: *mut NativeMeta,
    ) -> c_int;
    fn cbm_store_coverage_meta_clear(meta: *mut NativeMeta);
    fn cbm_store_coverage_get(
        store: *mut c_void,
        project: *const c_char,
        rows: *mut *mut Row,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_coverage_get_path(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        rows: *mut *mut Row,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_coverage_get_scope(
        store: *mut c_void,
        project: *const c_char,
        scope: *const c_char,
        rows: *mut *mut Row,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_free_coverage(rows: *mut Row, count: c_int);
    fn cbm_store_generation(
        store: *mut c_void,
        out: *mut c_char,
        capacity: usize,
    ) -> c_int;
    fn cbm_store_get_file_hash(
        store: *mut c_void,
        project: *const c_char,
        path: *const c_char,
        out: *mut FileHash,
    ) -> c_int;
    fn cbm_store_clear_file_hash(hash: *mut FileHash);
    fn cbm_path_info_utf8(path: *const c_char, info: *mut PathInfo) -> c_int;
    fn cbm_path_within_root(root: *const c_char, path: *const c_char) -> bool;
    fn cbm_sb_init(buffer: *mut Buffer);
    fn cbm_sb_append_n(buffer: *mut Buffer, text: *const c_char, length: usize);
    fn cbm_sb_free(buffer: *mut Buffer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_read_as_strtol_reads_them() {
        assert_eq!(leading_integer(b" \t-12x"), Some((-12, &b"x"[..])));
        assert_eq!(leading_integer(b"+7"), Some((7, &b""[..])));
        assert_eq!(leading_integer(b"- 1"), None);
        assert_eq!(leading_integer(b""), None);
        assert_eq!(
            leading_integer(b"99999999999999999999"),
            Some((i64::MAX, &b""[..]))
        );
        assert_eq!(
            leading_integer(b"-99999999999999999999"),
            Some((i64::MIN, &b""[..]))
        );
        assert_eq!(range_end(c"1-200"), 200);
        assert_eq!(range_end(c"none"), 0);
    }

    #[test]
    fn a_dropped_range_marks_the_list_as_incomplete() {
        let range = |start, end| Range { start, end };
        assert_eq!(ranges(b"3-4, 9"), (vec![range(3, 4), range(9, 9)], false));
        assert_eq!(ranges(b"1,+5"), (vec![range(1, 1)], true));
        assert_eq!(ranges(b"+5"), (vec![], true));
        assert_eq!(ranges(b"5-3"), (vec![], false));
        let full = vec!["1"; MAX_RANGES].join(",");
        assert!(!ranges(full.as_bytes()).1);
        assert!(ranges(format!("{full},2").as_bytes()).1);
    }
}
