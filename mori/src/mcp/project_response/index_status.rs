//! Tool index_status: the size, gaps and freshness of one project's index.

use std::ffi::{CStr, c_char, c_int, c_void};

use serde::{Serialize, Serializer};
use serde_json::value::RawValue;

use super::doc_links::{self, DocLinks};
use super::text;
use crate::ffi_output::{c_str, lend_mut};
use crate::index_coverage::{Meta, Project, Row, Rows, range_end};
use crate::request::{
    Arguments, Reply, Request, Store, boolean, optional, serve,
};

/// Samples per list with diagnostics "summary" and "full".
const SUMMARY_SAMPLES: usize = 5;
const FULL_SAMPLES: usize = 500;
const WORKTREE_SAMPLES: c_int = 16;

/// Pairs that serialize as one object in their order.
pub(super) struct Pairs<K, V>(pub(super) Vec<(K, V)>);

impl<K: Serialize, V: Serialize> Serialize for Pairs<K, V> {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

/// `cbm_git_context_t`.
#[repr(C)]
struct NativeGit {
    is_git: bool,
    is_worktree: bool,
    is_detached: bool,
    root_exists: bool,
    input_path: *const c_char,
    worktree_root: *const c_char,
    git_dir: *const c_char,
    git_common_dir: *const c_char,
    canonical_root: *const c_char,
    branch: *const c_char,
    branch_slug: *const c_char,
    head_sha: *const c_char,
    base_sha: *const c_char,
}

#[derive(Serialize)]
struct Git {
    is_git: bool,
    is_worktree: bool,
    is_detached: bool,
    root_exists: bool,
    worktree_root: Option<String>,
    git_dir: Option<String>,
    git_common_dir: Option<String>,
    canonical_root: Option<String>,
    branch: Option<String>,
    branch_slug: Option<String>,
    head_sha: Option<String>,
    base_sha: Option<String>,
}

impl Git {
    fn read(root: &CStr) -> Self {
        // SAFETY: Zero is a valid empty value of every field. C fills the
        // record with owned strings, which are copied before it is released.
        unsafe {
            let mut git: NativeGit = std::mem::zeroed();
            cbm_git_context_resolve(c_str(root), lend_mut(&mut git));
            let copy = |value| optional(value).map(text);
            let body = Self {
                is_git: git.is_git,
                is_worktree: git.is_worktree,
                is_detached: git.is_detached,
                root_exists: git.root_exists,
                worktree_root: copy(git.worktree_root),
                git_dir: copy(git.git_dir),
                git_common_dir: copy(git.git_common_dir),
                canonical_root: copy(git.canonical_root),
                branch: copy(git.branch),
                branch_slug: copy(git.branch_slug),
                head_sha: copy(git.head_sha),
                base_sha: copy(git.base_sha),
            };
            cbm_git_context_free(&mut git);
            body
        }
    }
}

/// `cbm_worktree_status_t`.
#[repr(C)]
struct NativeWorktree {
    available: bool,
    tracked_count: c_int,
    untracked_count: c_int,
    tracked_paths: *const *const c_char,
    tracked_sample_count: c_int,
    tracked_truncated: bool,
    untracked_paths: *const *const c_char,
    untracked_sample_count: c_int,
    untracked_truncated: bool,
}

#[derive(Serialize)]
struct Changes {
    count: c_int,
    paths: Vec<String>,
    truncated: bool,
}

/// What `git status` says. When it could not run, the counts are zero, and
/// only `available` tells that from a clean checkout.
struct Worktree {
    available: bool,
    tracked: Changes,
    untracked: Changes,
}

impl Worktree {
    fn read(root: &CStr) -> Self {
        // SAFETY: Zero is a valid empty value of every field. C fills the
        // record with owned samples, copied before it is released.
        unsafe {
            let mut status: NativeWorktree = std::mem::zeroed();
            let read = cbm_git_worktree_status(
                c_str(root),
                WORKTREE_SAMPLES,
                lend_mut(&mut status),
            ) == 0;
            let copy = |paths: *const *const c_char, count: c_int| {
                (0..usize::try_from(count).unwrap_or(0))
                    .filter_map(|index| optional(*paths.add(index)))
                    .map(text)
                    .collect()
            };
            let body = Self {
                available: status.available,
                tracked: Changes {
                    count: status.tracked_count,
                    paths: copy(
                        status.tracked_paths,
                        status.tracked_sample_count,
                    ),
                    truncated: status.tracked_truncated,
                },
                untracked: Changes {
                    count: status.untracked_count,
                    paths: copy(
                        status.untracked_paths,
                        status.untracked_sample_count,
                    ),
                    truncated: status.untracked_truncated,
                },
            };
            cbm_git_worktree_status_free(&mut status);
            Self {
                available: body.available && read,
                ..body
            }
        }
    }
}

#[derive(Serialize)]
struct Freshness {
    indexed_generation: String,
    status_available: bool,
    tracked_changes: Changes,
    untracked_source: Changes,
    indexed_checkout_sha: Option<String>,
    checkout_sha: Option<String>,
    verdict: &'static str,
    reason: &'static str,
    reasons: Vec<&'static str>,
    recommended_action: &'static str,
}

impl Freshness {
    /// Compare the checkout that was indexed with the one on disk. Only an
    /// equal commit, a readable status and no change count as current.
    fn new(
        indexed_at: Option<&CStr>,
        indexed_sha: Option<String>,
        git: &Git,
        worktree: Worktree,
    ) -> Self {
        let checkout_sha = git.head_sha.clone().filter(|sha| !sha.is_empty());
        let mismatch = indexed_sha.is_some()
            && checkout_sha.is_some()
            && indexed_sha != checkout_sha;
        let tracked = worktree.tracked.count > 0;
        let untracked = worktree.untracked.count > 0;
        let (verdict, recommended_action) = if indexed_sha.is_none() {
            ("unknown", "reindex_to_record_indexed_checkout")
        } else if mismatch || tracked {
            ("stale", "reindex_to_match_checkout")
        } else if checkout_sha.is_none() || !worktree.available || untracked {
            ("unknown", "reindex_to_record_indexed_checkout")
        } else {
            ("current", "use_graph")
        };
        let mut reasons: Vec<_> = [
            (indexed_sha.is_none(), "indexed_checkout_unavailable"),
            (mismatch, "indexed_checkout_mismatch"),
            (tracked, "tracked_changes_present"),
            (!worktree.available, "status_unavailable"),
            (untracked, "untracked_not_indexed"),
        ]
        .into_iter()
        .filter_map(|(applies, reason)| applies.then_some(reason))
        .collect();
        if reasons.is_empty() {
            reasons.push("indexed_checkout_current");
        }
        Self {
            indexed_generation: indexed_at.map(text).unwrap_or_default(),
            status_available: worktree.available,
            tracked_changes: worktree.tracked,
            untracked_source: worktree.untracked,
            indexed_checkout_sha: indexed_sha,
            checkout_sha,
            verdict,
            // The first reason dominates, for clients that read only one.
            reason: reasons[0],
            reasons,
            recommended_action,
        }
    }
}

/// A list that shows some of its rows and counts them all.
#[derive(Serialize)]
struct Sample<T> {
    files: Vec<T>,
    count: usize,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted: Option<usize>,
}

impl<T> Sample<T> {
    fn new(rows: &[&Row], limit: usize, body: fn(&Row) -> T) -> Self {
        Self {
            files: rows.iter().take(limit).map(|row| body(row)).collect(),
            count: rows.len(),
            truncated: rows.len() > limit,
            omitted: None,
        }
    }

    fn with_omitted(mut self) -> Self {
        self.omitted = self.truncated.then(|| self.count - self.files.len());
        self
    }
}

#[derive(Serialize)]
struct Partial {
    path: String,
    error_ranges: String,
}

#[derive(Serialize)]
struct Unusable {
    path: String,
    whole_file: bool,
    /// The end of the recorded range, which can be past the last line.
    range_end: i32,
}

#[derive(Serialize)]
struct Skipped {
    path: String,
    reason: String,
    phase: String,
}

#[derive(Serialize)]
struct Excluded {
    path: String,
    reason: String,
}

/// What the ignore rules exclude on purpose.
#[derive(Serialize)]
struct NotIndexed {
    dirs: Vec<String>,
    dirs_count: usize,
    files: Vec<Excluded>,
    files_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    files_count_relation: Option<&'static str>,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dirs_omitted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files_omitted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
}

const NOT_INDEXED_NOTE: &str = "Purposely not indexed — excluded BY DESIGN via gitignore/.cbmignore/skip-lists (see each file's reason). Not an error: change the ignore rules and re-index to include them.";
const COVERAGE_NOTE: &str = "Best-effort signal, not a completeness guarantee: parse_partial files WERE indexed, but constructs inside the listed line ranges (1-based) MAY be missing from the graph (tree-sitter error recovery still salvages some). skipped files were not indexed at all. Prefer text search (grep) for flagged files/ranges. Files absent from this list are NOT guaranteed to be fully indexed. (not_indexed entries are a separate, BY-DESIGN class — deliberate ignore rules, not failures.) Unresolved callsites need source verification because CALLS totals may be incomplete.";

#[derive(Serialize)]
struct Coverage {
    parse_partial: Sample<Partial>,
    parse_unusable: Sample<Unusable>,
    unresolved_calls: Sample<String>,
    skipped: Sample<Skipped>,
    not_indexed: NotIndexed,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage_note: Option<&'static str>,
}

impl Coverage {
    /// `ignored_total` is the number of ignored files that discovery counted.
    /// It stores a row for only some of them.
    fn new(rows: &[Row], ignored_total: Option<c_int>, limit: usize) -> Self {
        let mut partial = Vec::new();
        let mut unusable = Vec::new();
        let mut unresolved = Vec::new();
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        for row in rows {
            match row.kind().to_bytes() {
                b"parse_partial" => &mut partial,
                b"parse_unusable" => &mut unusable,
                b"unresolved_calls" => &mut unresolved,
                b"not_indexed_dir" => &mut dirs,
                b"not_indexed_file" => &mut files,
                _ => &mut skipped,
            }
            .push(row);
        }
        // Discovery counts the files that it may not read as well.
        let unreadable = skipped
            .iter()
            .filter(|row| row.kind().to_bytes() == b"not_indexed_unreadable")
            .count();
        let ignored_total = ignored_total
            .and_then(|total| {
                usize::try_from(total).ok()?.checked_sub(unreadable)
            })
            .filter(|&total| total >= files.len());
        let files_count = ignored_total.unwrap_or(files.len());
        let files_shown = files.len().min(limit);
        let gaps =
            !(partial.is_empty() && skipped.is_empty() && unresolved.is_empty());
        let excluded = !dirs.is_empty() || files_count > 0;
        Self {
            parse_partial: Sample::new(&partial, limit, |row| Partial {
                path: text(row.path()),
                error_ranges: text(row.detail()),
            })
            .with_omitted(),
            // These always show: naming lines helps no one when the parse
            // failed across the file.
            parse_unusable: Sample::new(&unusable, FULL_SAMPLES, |row| {
                Unusable {
                    path: text(row.path()),
                    whole_file: true,
                    range_end: range_end(row.detail()),
                }
            }),
            unresolved_calls: Sample::new(&unresolved, limit, |row| {
                text(row.path())
            }),
            skipped: Sample::new(&skipped, limit, |row| Skipped {
                path: text(row.path()),
                reason: text(row.detail()),
                phase: text(row.kind()),
            })
            .with_omitted(),
            not_indexed: NotIndexed {
                dirs: dirs
                    .iter()
                    .take(limit)
                    .map(|row| text(row.path()))
                    .collect(),
                dirs_count: dirs.len(),
                files: files
                    .iter()
                    .take(limit)
                    .map(|row| Excluded {
                        path: text(row.path()),
                        reason: text(row.detail()),
                    })
                    .collect(),
                files_count,
                files_count_relation: ignored_total.is_none().then_some("gte"),
                truncated: dirs.len() > limit || files_count > files_shown,
                dirs_omitted: (dirs.len() > limit).then(|| dirs.len() - limit),
                files_omitted: (files_count > files_shown)
                    .then(|| files_count - files_shown),
                note: (limit > 0 && excluded).then_some(NOT_INDEXED_NOTE),
            },
            coverage_note: (limit > 0 && gaps).then_some(COVERAGE_NOTE),
        }
    }
}

/// `cbm_mcp_watch_status_t`.
#[repr(C)]
struct NativeWatch {
    watched: bool,
    reason: *const c_char,
    strategy: *const c_char,
    poll_interval_ms: c_int,
    last_scan_unix_s: i64,
    index_failures: c_int,
}

/// Whether the background watcher keeps the project fresh.
#[derive(Serialize)]
#[serde(untagged)]
enum Watch {
    On {
        watched: bool,
        strategy: String,
        poll_interval_ms: c_int,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_scan_at: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        index_failures: Option<c_int>,
        #[serde(skip_serializing_if = "Option::is_none")]
        hint: Option<&'static str>,
    },
    Off {
        watched: bool,
        reason: String,
        hint: &'static str,
    },
}

const WATCH_HINT: &str = "To register this project for auto-sync, successfully re-index it from an active MCP session with auto_watch enabled.";
const FAILURES_HINT: &str = "The last automatic index runs failed, so this index is older than the files. Run index_repository to see the error.";

impl Watch {
    fn read(request: &Request<'_>, project: &CStr) -> Self {
        // SAFETY: The server is live. Its provider fills the record with
        // static strings.
        unsafe {
            let mut status: NativeWatch = std::mem::zeroed();
            cbm_mcp_read_watch_status(
                request.server(),
                c_str(project),
                lend_mut(&mut status),
            );
            if status.watched {
                let failed = status.index_failures > 0;
                Self::On {
                    watched: true,
                    strategy: text(optional(status.strategy).unwrap_or(c"")),
                    poll_interval_ms: status.poll_interval_ms,
                    last_scan_at: (status.last_scan_unix_s > 0)
                        .then(|| utc(status.last_scan_unix_s)),
                    index_failures: failed.then_some(status.index_failures),
                    hint: failed.then_some(FAILURES_HINT),
                }
            } else {
                Self::Off {
                    watched: false,
                    reason: text(optional(status.reason).unwrap_or(c"unknown")),
                    hint: WATCH_HINT,
                }
            }
        }
    }
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn utc(seconds: i64) -> String {
    let (days, second) =
        (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Count from 0000-03-01, so that a leap day ends its year.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524
        - day_of_era / 146_096)
        / 365;
    let day_of_year =
        day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = era * 400 + year_of_era + i64::from(month <= 2);
    format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

fn cross_repo(store: &Store<'_>, project: &CStr) -> Option<Box<RawValue>> {
    const MEM_CLASS_OTHER: c_int = 0;
    // SAFETY: The store is live. C returns an owned string or NULL.
    let json = unsafe {
        let json = cbm_cross_repo_status_json(store.as_ptr(), c_str(project));
        let copy = optional(json).map(CStr::to_owned);
        cbm_free(MEM_CLASS_OTHER, json.cast());
        copy?
    };
    RawValue::from_string(json.into_string().ok()?).ok()
}

/// The status, and what to do about any other than "ready". A count below
/// zero is a table that could not be read, even if the other one was.
fn state(nodes: c_int, edges: c_int) -> (&'static str, Option<&'static str>) {
    let hint = match (nodes < 0, edges < 0) {
        (true, true) => {
            "The nodes and edges tables could not be read; the database may be corrupt. Re-run index_repository(repo_path=...) or remove the project cache and re-index."
        }
        (true, false) => {
            "The nodes table could not be read; the database may be corrupt. Re-run index_repository(repo_path=...) or remove the project cache and re-index."
        }
        (false, true) => {
            "The edges table could not be read; the database may be corrupt. Re-run index_repository(repo_path=...) or remove the project cache and re-index."
        }
        (false, false) if nodes == 0 => {
            return (
                "empty",
                Some(
                    "Project is empty. Re-run index_repository(repo_path=...) to populate.",
                ),
            );
        }
        (false, false) => return ("ready", None),
    };
    ("error", Some(hint))
}

#[derive(Serialize)]
struct Body {
    project: String,
    nodes: c_int,
    edges: c_int,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    indexed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<Git>,
    #[serde(skip_serializing_if = "Option::is_none")]
    freshness: Option<Freshness>,
    #[serde(flatten)]
    coverage: Coverage,
    #[serde(skip_serializing_if = "Option::is_none")]
    cross_repo: Option<Box<RawValue>>,
    doc_links: DocLinks,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
    watch: Watch,
}

fn status(request: &Request<'_>) -> Result<Reply, Reply> {
    let project = request.required_project()?;
    let store = request.unverified_store(&project)?;
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let verbose = arguments.get("verbose").and_then(boolean).unwrap_or(false);
    let samples = match arguments.string("diagnostics").as_deref() {
        Some(level) if level == c"summary" => SUMMARY_SAMPLES,
        Some(level) if level == c"full" => FULL_SAMPLES,
        _ => 0,
    };

    let (mut nodes, mut edges) = (0, 0);
    // SAFETY: The store is live, and C writes both counts.
    unsafe {
        cbm_mcp_read_project_stats(
            store.as_ptr(),
            c_str(&project),
            &mut nodes,
            &mut edges,
        );
    }
    let (status, hint) = state(nodes, edges);
    let unreadable = nodes < 0 || edges < 0;
    let record = Project::read(&store, &project);
    let indexed_at = record.as_ref().and_then(Project::indexed_at);
    let meta = Meta::read(&store, &project);
    let (git, freshness) = record
        .as_ref()
        .filter(|_| verbose)
        .map(|record| {
            let root = record.root_path().unwrap_or(c"");
            let git = Git::read(root);
            let sha = meta.as_ref().and_then(Meta::checkout_sha).map(text);
            let freshness =
                Freshness::new(indexed_at, sha, &git, Worktree::read(root));
            (git, freshness)
        })
        .unzip();
    let rows = Rows::all(&store, &project);
    let ignored_total = meta
        .as_ref()
        .filter(|meta| meta.describes(indexed_at))
        .map(Meta::ignored_files);
    let or_empty = |value: Option<&CStr>| text(value.unwrap_or(c""));
    Ok(request.formatted(&Body {
        project: text(&project),
        nodes: if unreadable { 0 } else { nodes },
        edges: if unreadable { 0 } else { edges },
        status,
        root_path: record.as_ref().map(|it| or_empty(it.root_path())),
        indexed_at: record.as_ref().map(|_| or_empty(indexed_at)),
        git,
        freshness,
        coverage: Coverage::new(rows.get(), ignored_total, samples),
        cross_repo: cross_repo(&store, &project),
        doc_links: doc_links::read(&store, &project, samples == FULL_SAMPLES),
        hint,
        watch: Watch::read(request, &project),
    }))
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_index_status(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe {
        serve(server, arguments, c"index_status failed", |request| {
            status(request).unwrap_or_else(|reply| reply)
        })
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::size_of;

    assert!(size_of::<NativeGit>() == 80);
    assert!(size_of::<NativeWorktree>() == 48);
    assert!(size_of::<NativeWatch>() == 48);
};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_free(class: c_int, block: *mut c_void);
    fn cbm_cross_repo_status_json(
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_git_context_resolve(
        path: *const c_char,
        out: *mut NativeGit,
    ) -> c_int;
    fn cbm_git_context_free(git: *mut NativeGit);
    fn cbm_git_worktree_status(
        root: *const c_char,
        samples: c_int,
        out: *mut NativeWorktree,
    ) -> c_int;
    fn cbm_git_worktree_status_free(status: *mut NativeWorktree);
    fn cbm_mcp_read_project_stats(
        store: *mut c_void,
        project: *const c_char,
        nodes: *mut c_int,
        edges: *mut c_int,
    );
    fn cbm_mcp_read_watch_status(
        server: *mut c_void,
        project: *const c_char,
        out: *mut NativeWatch,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_handles_leap_days_and_century_years() {
        for (seconds, expected) in [
            (1, "1970-01-01T00:00:01Z"),
            (951_868_799, "2000-02-29T23:59:59Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
            (1_767_225_599, "2025-12-31T23:59:59Z"),
            (253_402_300_800, "10000-01-01T00:00:00Z"),
        ] {
            assert_eq!(utc(seconds), expected);
        }
    }
}
