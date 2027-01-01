//! The reply after the pipeline ran in this process.

use std::env;
use std::ffi::{CStr, CString, c_int};
use std::fs::File;
use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use super::json::{Json, Object};
use super::native::{self, Gap, Level, PATH_CAPACITY, Pipeline, log};
use super::{bounded, json_reply};
use crate::file_access::NO_PERMISSION;
use crate::index_coverage::{Rows, range_end};
use crate::project_response::text;
use crate::request::{Reply, Request, Store};

/// Examples per list. The log file and index_status have the whole lists.
const MAX_EXAMPLES: usize = 5;
const HINT_CAPACITY: usize = 1024;

/// Results of `cbm_pipeline_run`, in pipeline.h.
const DONE: c_int = 0;
const ABORT_PRESERVE_DB: c_int = -2;
const PERSIST_FAILED: c_int = -4;
const ABORT_OVER_BUDGET: c_int = -5;
const RESOURCE_LIMIT: c_int = -6;

pub(super) struct Report<'a> {
    pub(super) request: &'a Request<'a>,
    pub(super) project: &'a CStr,
    pub(super) root: &'a CStr,
    pub(super) pipeline: &'a Pipeline,
    pub(super) persistence: bool,
    /// The project had an index before this run.
    pub(super) was_servable: bool,
}

impl Report<'_> {
    pub(super) fn reply(&self, status: c_int) -> Reply {
        let mut out = Object::default().with("project", text(self.project));
        match status {
            DONE => self.put_index(&mut out),
            ABORT_OVER_BUDGET => self.put_over_budget(&mut out),
            ABORT_PRESERVE_DB if !self.pipeline.stopped_by().is_empty() => {
                out.put("status", "aborted_previous_preserved");
                self.put_stopped_by(&mut out);
                self.put_unreadable(&mut out);
            }
            ABORT_PRESERVE_DB => {
                out.put("status", "aborted_previous_preserved");
                out.put("hint", "Indexing aborted before publication; the previous index is intact and still serving. Causes: files changed while the run was in flight, or a discovery/manifest phase failed transiently. Retry; if it repeats, check the run log.");
                self.put_unreadable(&mut out);
            }
            PERSIST_FAILED => {
                out.put("status", "persist_failed");
                out.put("hint", "The validated staging database could not be published. Check free disk space and permissions on the cache directory; the previous index may have been rolled back.");
            }
            RESOURCE_LIMIT if self.pipeline.violation().resource != 0 => {
                self.put_limit(&mut out);
            }
            _ => {
                self.put_failure(&mut out);
                self.put_unreadable(&mut out);
            }
        }
        json_reply(&out, status != DONE)
    }

    fn put_index(&self, out: &mut Object<'_>) {
        let gaps = self.pipeline.gaps();
        let log_file = write_log(self.project, &gaps);
        self.put_left_out(out);

        let store = self.request.find_store(self.project);
        let rows = store
            .as_ref()
            .and_then(|store| Rows::checked(store, self.project));
        let partial = match &rows {
            // The store also has the gaps of files that this run did not
            // visit again.
            Some(rows) => {
                let gaps: Vec<_> = rows
                    .get()
                    .iter()
                    .filter(|row| {
                        !matches!(
                            row.kind().to_bytes(),
                            b"not_indexed_dir" | b"not_indexed_file"
                        )
                    })
                    .map(|row| Gap {
                        path: row.path(),
                        reason: row.detail(),
                        phase: row.kind(),
                    })
                    .collect();
                put_gaps(out, &gaps, log_file.as_deref())
            }
            None => put_gaps(out, &gaps, log_file.as_deref()),
        };
        if let Some(files) = store.as_ref().and_then(|store| {
            native::indexed_files(store.as_ptr(), self.project)
        }) {
            out.put("files_indexed", files);
            if files > 0 {
                let tenths = partial as i64 * 1000 / i64::from(files);
                out.put("parse_partial_pct", tenths as f64 / 10.0);
            }
        }
        if store.as_ref().is_some_and(|store| {
            native::inputs_moved(store.as_ptr(), self.project)
        }) {
            out.put("changed_during_run", "Files or commits changed while this run was reading. A watched project is indexed again soon; otherwise run index_repository again.");
        }
        let is_degraded = self.put_counts(out, store.as_ref());

        let has_adr = native::has_adr(
            store.as_ref().map_or(std::ptr::null_mut(), Store::as_ptr),
            self.project,
            self.root,
        );
        out.put("adr_present", has_adr);
        if !has_adr && !is_degraded {
            out.put("adr_hint", "Project indexed. Consider creating an Architecture Decision Record: explore the codebase with get_architecture(aspects=['all']), then use manage_adr(mode='update') to persist architectural insights across sessions.");
        }
        let has_artifact = native::has_artifact(self.root);
        out.put("artifact_present", has_artifact);
        if self.persistence && has_artifact {
            out.put("artifact_hint", "Persistent artifact written to .codebase-memory/graph.db.zst. Commit this file to share the index with teammates.");
        }
        out.put("status", if is_degraded { "degraded" } else { "indexed" });
        let (route, reason) = self.pipeline.route();
        if let Some(route) = route {
            out.put("route", text(route));
        }
        if let Some(reason) = reason {
            out.put("route_reason", text(reason));
        }
        if self.pipeline.migrated_format() {
            out.put("format_migration", true);
        }
    }

    /// Directories and files that discovery left out on purpose.
    fn put_left_out(&self, out: &mut Object<'_>) {
        let excluded = self.pipeline.excluded();
        if !excluded.is_empty() {
            let dirs: Vec<_> = excluded
                .iter()
                .take(MAX_EXAMPLES)
                .map(|path| text(path))
                .collect();
            out.put(
                "excluded",
                Object::default()
                    .with("dirs", dirs)
                    .with("count", excluded.len())
                    .with("truncated", excluded.len() > MAX_EXAMPLES),
            );
        }
        let (files, total) = self.pipeline.ignored();
        let unreadable = self.put_unreadable(out);
        let total = total - unreadable as c_int;
        out.put("not_indexed_files_count", total);
        if total == 0 {
            return;
        }
        let examples: Vec<_> = files
            .iter()
            .filter(|file| !is_unreadable(file))
            .take(MAX_EXAMPLES)
            .map(|file| {
                Object::default()
                    .with("path", text(file.path()))
                    .with("reason", text(file.reason()))
            })
            .collect();
        let is_truncated = total > examples.len() as c_int;
        out.put(
            "not_indexed_files",
            Object::default()
                .with("files", Json::List(examples))
                .with("count", total)
                .with("truncated", is_truncated)
                .with("note", "Excluded by design (gitignore/.cbmignore/skip-lists); examples only — full list in 'logfile'."),
        );
    }

    /// Files and folders that Mori may not read. Returns how many.
    fn put_unreadable(&self, out: &mut Object<'_>) -> usize {
        let (files, _) = self.pipeline.ignored();
        let unreadable = || files.iter().filter(|file| is_unreadable(file));
        let count = unreadable().count();
        if count > 0 {
            let paths: Vec<_> = unreadable()
                .take(MAX_EXAMPLES)
                .map(|file| text(file.path()))
                .collect();
            out.put(
                "unreadable_files",
                Object::default()
                    .with("files", paths)
                    .with("count", count)
                    .with("truncated", count > MAX_EXAMPLES)
                    .with("note", "No read permission for these files or folders. The index keeps what it has of them, which can be out of date. What it never had is missing. Without a file such as go.mod or tsconfig.json, links between other files are missing. Without an ignore file such as .gitignore, nothing is indexed. Allow reading, or name the file in .cbmignore, then run index_repository again."),
            );
        }
        count
    }

    /// The size of the graph. True when the store lacks nodes that this run
    /// wrote.
    fn put_counts(
        &self,
        out: &mut Object<'_>,
        store: Option<&Store<'_>>,
    ) -> bool {
        let (expected_nodes, expected_edges) = self.pipeline.committed();
        let lost = |nodes| native::lost_nodes(expected_nodes, nodes);
        let (mut nodes, mut edges) = (0, 0);
        let mut is_degraded = true;
        if let Some(store) = store {
            (nodes, edges) = native::counts(store.as_ptr(), self.project);
            if nodes < 0 {
                nodes = 0;
                edges = edges.max(0);
            } else if lost(nodes) {
                native::checkpoint(store.as_ptr());
                let again = native::counts(store.as_ptr(), self.project);
                if again.0 >= 0 {
                    nodes = again.0;
                }
                if again.1 >= 0 {
                    edges = again.1;
                }
                is_degraded = lost(nodes);
            } else {
                is_degraded = false;
            }
        }
        out.put("nodes", nodes);
        out.put("edges", edges);
        if expected_nodes >= 0 {
            out.put("expected_nodes", expected_nodes);
            out.put("expected_edges", expected_edges);
        }
        if !is_degraded {
            return false;
        }
        if store.is_some() {
            out.put("hint", "Persisted far fewer nodes than indexed — likely durability loss from a hard-killed sibling process. Re-run index_repository(repo_path=...) to rebuild.");
            log(
                Level::Warn,
                c"dump.verify",
                &[
                    (c"expected_nodes", &number(expected_nodes)),
                    (c"persisted_nodes", &number(nodes)),
                ],
            );
        } else {
            out.put("hint", "Index database failed integrity check and was removed. Re-run index_repository(repo_path=...) to rebuild.");
            let known = if expected_nodes >= 0 {
                c"set"
            } else {
                c"unknown"
            };
            log(
                Level::Warn,
                c"dump.verify",
                &[(c"reason", c"store_missing"), (c"expected_nodes", known)],
            );
        }
        true
    }

    fn put_over_budget(&self, out: &mut Object<'_>) {
        let (budget, peak) = native::memory();
        log(
            Level::Error,
            c"index.abort",
            &[
                (c"reason", c"over_memory_budget"),
                (c"project", self.project),
                (c"budget_mb", &number(budget)),
                (c"peak_rss_mb", &number(peak)),
            ],
        );
        out.put("status", "error");
        out.put("reason", "over_memory_budget");
        out.put("previous_index", "preserved");
        out.put("budget_mb", budget);
        out.put("peak_rss_mb", peak);
        // The peak is where the run stopped, just above the budget, so a retry
        // with a little more fails again. An index of the Linux kernel needed
        // 1.32 times the budget that stopped it. Round up, or a budget of 1
        // suggests itself.
        let suggested = if budget > 0 {
            budget.wrapping_mul(3).wrapping_add(1) / 2
        } else {
            0
        };
        if suggested > 0 {
            out.put("suggested_budget_mb", suggested);
        }
        out.put("hint", format!("Indexing stopped: resident memory stayed above the budget after backpressure; no partial graph was published and the previous index still serves. peak_rss_mb is where indexing was STOPPED, not what this repo needs — the real requirement is higher, so retrying just above the peak will fail again. Retry with CBM_MEM_BUDGET_MB={suggested} (1.5x the current budget) if the machine has the RAM, or lower CBM_WORKERS, or exclude large subtrees."));
    }

    fn put_limit(&self, out: &mut Object<'_>) {
        let violation = self.pipeline.violation();
        let key = violation.config_key().to_string_lossy();
        out.put("status", "error");
        out.put("code", "resource_limit_exceeded");
        out.put("stage", "discovery");
        out.put("resource", text(violation.name()));
        out.put("observed", violation.observed);
        out.put("limit", violation.limit);
        out.put("unit", text(violation.unit()));
        out.put("retryable", true);
        out.put(
            "serving_index_preserved",
            self.was_servable && native::is_servable(self.project),
        );
        out.put("message", format!("Index discovery exceeded {key}"));
    }

    fn put_stopped_by(&self, out: &mut Object<'_>) {
        let file = self.pipeline.stopped_by();
        let (why, what) = if file == c".codebase-memory.json" {
            (
                "cannot read it, or its content is not valid",
                "Repair or delete the file",
            )
        } else {
            ("could not read it, or it kept changing", "Check the file")
        };
        let index = if self.was_servable {
            " The previous index is intact and still serving."
        } else {
            ""
        };
        let name = file.to_string_lossy();
        let hint = format!(
            "Indexing stopped because of the file {name}. Mori {why}. {what}, then run index_repository again.{index}"
        );
        out.put("file", text(file));
        out.put("hint", text(&bounded(hint.into_bytes(), HINT_CAPACITY)));
    }

    fn put_failure(&self, out: &mut Object<'_>) {
        out.put("status", "error");
        // Only a missing root is unavailable. A subtree that does not open is
        // a failure of the pipeline.
        out.put(
            "reason",
            if native::is_directory(self.root) {
                "pipeline_failed"
            } else {
                "target_unavailable"
            },
        );
        let error = self.pipeline.export_error();
        if error.is_empty() {
            out.put("hint", "Pipeline failed. Check repo_path exists and contains source files. Try mode='fast' for a quicker diagnostic run.");
            return;
        }
        // The export runs after the graph is published.
        let hint = [
            b"Index database was published, but the persistence artifact export failed for repo_path/.codebase-memory (",
            error.to_bytes(),
            b"). Use a writable checkout, or re-run with --persistence false if the shared artifact is not needed.",
        ];
        out.put("hint", text(&bounded(hint.concat(), HINT_CAPACITY)));
    }
}

fn is_unreadable(file: &native::Ignored) -> bool {
    file.reason().to_bytes() == NO_PERMISSION
}

fn number(value: c_int) -> CString {
    bounded(value.to_string().into_bytes(), PATH_CAPACITY)
}

/// The gaps by kind. Returns how many files parsed in part.
fn put_gaps(
    out: &mut Object<'_>,
    gaps: &[Gap<'_>],
    log_file: Option<&CStr>,
) -> usize {
    let of =
        |phase: &'static CStr| gaps.iter().filter(move |gap| gap.phase == phase);
    // The files of these phases are in the graph. A reader takes a file in
    // `skipped` as absent from it.
    let skipped = || {
        gaps.iter().filter(|gap| {
            !matches!(
                gap.phase.to_bytes(),
                b"parse_partial" | b"parse_unusable" | b"unresolved_calls"
            )
        })
    };
    let skipped_count = skipped().count();
    out.put("skipped_count", skipped_count);
    out.put("unresolved_calls_count", of(c"unresolved_calls").count());
    if let Some(path) = log_file {
        out.put("logfile", text(path));
    }
    if skipped_count > 0 {
        let files = skipped().take(MAX_EXAMPLES).map(|gap| {
            Object::default()
                .with("path", text(gap.path))
                .with("reason", text(gap.reason))
                .with("phase", text(gap.phase))
        });
        out.put("skipped", examples(files.collect(), skipped_count));
    }

    let partial = of(c"parse_partial").count();
    out.put("parse_partial_count", partial);
    if partial > 0 {
        let files = of(c"parse_partial").take(MAX_EXAMPLES).map(|gap| {
            Object::default()
                .with("path", text(gap.path))
                .with("error_ranges", text(gap.reason))
        });
        out.put(
            "parse_partial",
            examples(files.collect(), partial).with("note", "Indexed, but constructs in these line ranges may be missing (best-effort signal); examples only — full list via index_status or 'logfile'."),
        );
    }

    let unusable = of(c"parse_unusable").count();
    out.put("parse_unusable_count", unusable);
    if unusable > 0 {
        let files = of(c"parse_unusable").take(MAX_EXAMPLES).map(|gap| {
            // The end of the range, not the length of the file: a grammar can
            // end an error after the last line.
            Object::default()
                .with("path", text(gap.path))
                .with("whole_file", true)
                .with("range_end", range_end(gap.reason))
        });
        out.put(
            "parse_unusable",
            examples(files.collect(), unusable).with("note", "Indexed, but the parse failed across nearly the whole file, so line ranges are not useful here — read the source directly."),
        );
    }
    partial
}

fn examples(files: Vec<Object<'static>>, count: usize) -> Object<'static> {
    Object::default()
        .with("files", Json::List(files))
        .with("count", count)
        .with("truncated", count > MAX_EXAMPLES)
}

/// Write every gap of this run to a file, if there is one.
fn write_log(project: &CStr, gaps: &[Gap<'_>]) -> Option<CString> {
    if gaps.is_empty() {
        return None;
    }
    let chosen = env::var_os("CBM_INDEX_LOG").filter(|path| !path.is_empty());
    let path = if let Some(path) = chosen {
        let path = path.into_encoded_bytes();
        // Cut to the capacity, it would name another file.
        if path.len() >= PATH_CAPACITY {
            log(
                Level::Warn,
                c"index.logfile_path_too_long",
                &[(c"source", c"CBM_INDEX_LOG")],
            );
            return None;
        }
        path
    } else {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let name = format!("-{}.log", now.as_secs());
        let directory = native::log_directory()?;
        let parts: [&[u8]; 4] = [
            directory.to_bytes(),
            b"/",
            project.to_bytes(),
            name.as_bytes(),
        ];
        parts.concat()
    };
    let path = bounded(path, PATH_CAPACITY);
    let Ok(mut file) = File::create(native::os_path(&path)) else {
        log(Level::Warn, c"index.logfile_open_fail", &[(c"path", &path)]);
        return None;
    };
    let partial = gaps
        .iter()
        .filter(|gap| gap.phase == c"parse_partial")
        .count();
    let skipped = gaps.len() - partial;
    let mut lines = b"# Mori index coverage report\n# project=".to_vec();
    lines.extend(project.to_bytes());
    lines.extend(
        format!(" skipped={skipped} parse_partial={partial}\n").as_bytes(),
    );
    lines.extend(b"# columns: phase\treason\tpath\n");
    for gap in gaps {
        let fields = [gap.phase, gap.reason, gap.path].map(CStr::to_bytes);
        lines.extend(fields.join(&b'\t'));
        lines.push(b'\n');
    }
    // A log that is cut short is still a help.
    let _ = file.write_all(&lines);
    Some(path)
}
