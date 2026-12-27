//! Index in a worker process, and go on without a file that breaks it.

use std::ffi::{CStr, CString, c_int};
use std::fs::{self, File};
use std::io::Write as _;
use std::process;

use super::json::Object;
use super::native::{
    self, CLEAN, CRASH, EXIT_NONZERO, HANG, Host, Level, PATH_CAPACITY, Policy,
    SPAWN_FAILED, WorkerResult, log, outcome_name,
};
use super::{async_hint, bounded, json_reply};
use crate::project_response::text;
use crate::request::{Arguments, Reply};

const HINT_CAPACITY: usize = 1024;
/// The longest line that the reader of the journal took.
const LINE_CAPACITY: usize = 1024;
const DEFAULT_RESTARTS: c_int = 100;

/// `cbm_mcp_supervised_result_disposition_t`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub(super) enum Disposition {
    /// No worker ran, or a clean one said nothing.
    Fallback,
    Success,
    Resource,
    /// The worker failed, and it is gone with its children.
    Contained,
    /// Cancelled, or a process may be left. Do not start another worker.
    Unsafe,
}

pub(super) fn disposition(
    spawned: bool,
    result: Option<&WorkerResult>,
) -> Disposition {
    let Some(result) =
        result.filter(|result| spawned && result.outcome != SPAWN_FAILED)
    else {
        return Disposition::Fallback;
    };
    if result.cancellation_requested
        || !result.tree_quiesced
        || result.supervision_failed
    {
        Disposition::Unsafe
    } else if result.violation.resource != 0 {
        Disposition::Resource
    } else if result.outcome != CLEAN {
        Disposition::Contained
    } else if result.response.is_null() {
        Disposition::Fallback
    } else {
        Disposition::Success
    }
}

/// `cbm_mcp_index_request_facts_t`: what a reply about a limit needs to know
/// of the whole request. An earlier worker can publish and then crash.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Facts {
    serving_index_existed: bool,
    publication_committed: bool,
}

impl Facts {
    pub(super) fn begin(args: &CStr) -> Self {
        Self {
            serving_index_existed: is_servable(args),
            publication_committed: false,
        }
    }

    pub(super) fn record(&mut self, result: &WorkerResult) {
        self.publication_committed |= result.publication_committed;
    }
}

fn root(args: &CStr) -> Option<CString> {
    Arguments::parse(args).ok()?.string("repo_path")
}

/// Whether the project of these worker arguments has an index now.
fn is_servable(args: &CStr) -> bool {
    let arguments = Arguments::parse(args).unwrap_or_default();
    let root = arguments.string("repo_path");
    let name = arguments.string("name");
    native::project_key(root.as_deref(), name.as_deref())
        .is_some_and(|project| native::is_servable(&project))
}

fn failure(mut body: Object<'_>, args: &CStr) -> Reply {
    if let Some(root) = root(args) {
        body.put("repo_path", text(&root));
    }
    json_reply(&body, true)
}

fn outcome_body(outcome: c_int) -> Object<'static> {
    Object::default()
        .with("status", "error")
        .with("outcome", text(outcome_name(outcome)))
}

fn worker_failed(args: &CStr, outcome: c_int) -> Reply {
    let hint = match outcome {
        SPAWN_FAILED => {
            "Indexing worker could not be started. Supervision is mandatory in a CBM host, so no in-process fallback was attempted."
        }
        HANG => {
            "Indexing worker timed out (a file made no progress). The worker was terminated and the server survived. Re-run to retry."
        }
        CRASH => {
            "Indexing worker crashed on a file. The crash was contained (the server survived). Re-run to retry; a future release isolates the culprit file."
        }
        CLEAN => {
            "Indexing worker exited without a valid response. No in-process fallback was attempted."
        }
        _ => {
            "Indexing worker did not complete successfully. The failure was contained and no in-process fallback was attempted."
        }
    };
    failure(outcome_body(outcome).with("hint", hint), args)
}

fn worker_stopped(args: &CStr, outcome: c_int, is_cancelled: bool) -> Reply {
    let hint = if is_cancelled {
        concat!(
            "Indexing worker was cancelled. No in-process retry was started. ",
            async_hint!()
        )
    } else {
        "Indexing worker process-tree containment failed. No in-process retry was started; inspect daemon logs."
    };
    failure(outcome_body(outcome).with("hint", hint), args)
}

/// The reply for a worker that ended well and wrote no response. It names how
/// far the worker came.
pub(crate) fn no_response(args: &CStr, result: Option<&WorkerResult>) -> Reply {
    let or = |text: Option<&CStr>, other: &'static CStr| {
        text.filter(|text| !text.is_empty())
            .unwrap_or(other)
            .to_owned()
    };
    let phase = or(result.map(WorkerResult::last_phase), c"unknown");
    let worker_log = or(result.map(WorkerResult::worker_log), c"unavailable");
    let (reason, message): (&str, &[u8]) = if result
        .is_some_and(|r| r.response_rejected)
    {
        ("malformed_response", b"Indexing worker returned an incomplete or invalid tool response. Last phase reached: ")
    } else {
        ("no_response", b"Indexing worker exited cleanly (exit 0) without writing a response; the index was not published. Last phase reached: ")
    };
    let hint = [
        message,
        phase.to_bytes(),
        b". Inspect the worker log: ",
        worker_log.to_bytes(),
    ];
    let body = outcome_body(CLEAN)
        .with("reason", reason)
        .with("last_phase", text(&phase))
        .with("worker_log", text(&worker_log))
        .with("hint", text(&bounded(hint.concat(), HINT_CAPACITY)));
    failure(body, args)
}

pub(super) fn over_limit(
    args: &CStr,
    result: &WorkerResult,
    facts: Option<&Facts>,
) -> Reply {
    // An index that appeared during the request was not preserved, and neither
    // was one that a worker began to replace.
    let is_preserved = facts.is_some_and(|facts| {
        facts.serving_index_existed && !facts.publication_committed
    }) && !result.publication_committed
        && is_servable(args);
    let violation = &result.violation;
    let key = violation.config_key().to_string_lossy();
    let is_probe = result.resource_probe_failed;
    let (code, message) = if is_probe {
        let message = format!("Worker resource measurement failed for {key}");
        ("resource_probe_failed", message)
    } else {
        let message = format!("Index worker exceeded {key}");
        ("resource_limit_exceeded", message)
    };
    let mut body = Object::default()
        .with("status", "error")
        .with("code", code)
        .with("stage", "worker")
        .with("resource", text(violation.name()));
    if !is_probe {
        body.put("observed", violation.observed);
        body.put("limit", violation.limit);
        body.put("unit", text(violation.unit()));
    }
    body.put("retryable", true);
    body.put("serving_index_preserved", is_preserved);
    body.put("message", message);
    failure(body, args)
}

/// How one worker ended.
enum Attempt {
    Indexed(Reply),
    /// It ended well and wrote no response.
    Silent(Reply),
    OverLimit(Reply),
    NotStarted(c_int),
    Stopped(Reply),
    Failed(c_int),
}

struct Supervisor<'a> {
    host: &'a Host,
    args: &'a CStr,
    policy: &'a Policy,
    facts: Facts,
    /// The time limit is of the request, not of one worker.
    started_ms: u64,
}

impl Supervisor<'_> {
    fn attempt(
        &mut self,
        journal: Option<&CStr>,
        quarantine: Option<&CStr>,
    ) -> Attempt {
        let (spawned, mut worker) = self.host.spawn_worker(
            self.args,
            self.policy,
            journal,
            quarantine,
            self.started_ms,
        );
        let result = worker.result();
        let outcome = result.outcome;
        self.facts.record(result);
        if result.response_missing {
            return Attempt::Silent(no_response(self.args, Some(result)));
        }
        match disposition(spawned, Some(result)) {
            Disposition::Fallback => Attempt::NotStarted(outcome),
            Disposition::Success => match worker.take_response() {
                Some(response) => Attempt::Indexed(response),
                None => Attempt::NotStarted(outcome),
            },
            Disposition::Resource => Attempt::OverLimit(over_limit(
                self.args,
                result,
                Some(&self.facts),
            )),
            Disposition::Contained => Attempt::Failed(outcome),
            Disposition::Unsafe => Attempt::Stopped(worker_stopped(
                self.args,
                outcome,
                result.cancellation_requested,
            )),
        }
    }

    /// Start workers until one ends well. Each writes a journal of the files
    /// it has open. A file that is open in two failures in a row goes to the
    /// quarantine, one per failure and the longest open first: it is the one
    /// that hangs, and the best guess for a crash. The next worker skips it
    /// and reports it. If no file is open twice, the fault is not in a file.
    fn recover(&mut self, mut last_outcome: c_int) -> Reply {
        let journal = Scratch::new(b".marker");
        let quarantine = Scratch::new(b".quarantine");
        let _ = File::create(quarantine.path());
        let mut quarantined = 0;
        let mut previous: Option<Vec<CString>> = None;
        for attempt in 1..=restart_cap() {
            let ended = self.attempt(Some(&journal.0), Some(&quarantine.0));
            let outcome = match ended {
                Attempt::Indexed(reply)
                | Attempt::Silent(reply)
                | Attempt::OverLimit(reply)
                | Attempt::Stopped(reply) => return reply,
                Attempt::NotStarted(outcome) => {
                    log(
                        Level::Error,
                        c"index.supervisor.recovery_start_failed",
                        &[
                            (c"original_outcome", outcome_name(last_outcome)),
                            (c"recovery_outcome", outcome_name(outcome)),
                        ],
                    );
                    break;
                }
                Attempt::Failed(outcome) => outcome,
            };
            last_outcome = outcome;
            let phase = match outcome {
                HANG => c"hang",
                CRASH => c"crash",
                EXIT_NONZERO => c"error",
                _ => break,
            };
            let open = open_files(&fs::read(journal.path()).unwrap_or_default());
            journal.remove();
            let suspect = previous.as_ref().map(|previous| {
                open.iter().find(|file| previous.contains(file))
            });
            if open.is_empty() || suspect == Some(None) {
                log(
                    Level::Warn,
                    c"index.supervisor.unattributable",
                    &[(c"action", c"give_up")],
                );
                break;
            }
            if let Some(Some(file)) = suspect {
                if !quarantine.append(file, phase) {
                    log(
                        Level::Warn,
                        c"index.supervisor.quarantine_write_fail",
                        &[(c"path", file)],
                    );
                    break;
                }
                quarantined += 1;
                log(
                    Level::Warn,
                    c"index.file_quarantined",
                    &[
                        (c"path", file),
                        (c"outcome", phase),
                        (c"attempt", &number(attempt)),
                    ],
                );
            }
            previous = Some(open);
        }
        journal.remove();
        if quarantined == 0 {
            return worker_failed(self.args, last_outcome);
        }
        // A graph without the known bad files is better than none.
        match self.attempt(None, Some(&quarantine.0)) {
            Attempt::Indexed(reply) => {
                log(
                    Level::Error,
                    c"index.supervisor.partial",
                    &[
                        (c"quarantined", &number(quarantined)),
                        (c"outcome", outcome_name(last_outcome)),
                    ],
                );
                reply
            }
            Attempt::OverLimit(reply) | Attempt::Stopped(reply) => reply,
            Attempt::Silent(_) | Attempt::NotStarted(_) | Attempt::Failed(_) => {
                worker_failed(self.args, last_outcome)
            }
        }
    }
}

/// Index in a worker. This process never runs the pipeline in its place.
pub(super) fn run(host: &Host, args: &CStr, policy: &Policy) -> Reply {
    host.close_store();
    let mut supervisor = Supervisor {
        host,
        args,
        policy,
        started_ms: native::now_ms(),
        // Only a reply about a worker limit reports these.
        facts: if policy.limits_workers() {
            Facts::begin(args)
        } else {
            Facts::default()
        },
    };
    let reply = match supervisor.attempt(None, None) {
        Attempt::Indexed(reply)
        | Attempt::Silent(reply)
        | Attempt::OverLimit(reply)
        | Attempt::Stopped(reply) => reply,
        Attempt::NotStarted(outcome) => worker_failed(args, outcome),
        Attempt::Failed(outcome) => supervisor.recover(outcome),
    };
    host.close_store();
    reply
}

/// How often a failed worker starts again.
pub(crate) fn restart_cap() -> c_int {
    const NAME: &CStr = c"CBM_INDEX_MAX_RESTARTS";
    let Some(value) = native::environment_number(NAME) else {
        let value = native::environment_text(NAME);
        if !value.is_empty() {
            log(
                Level::Warn,
                c"index.restart_cap.ignored",
                &[(c"value", &value), (c"action", c"using_default")],
            );
        }
        return DEFAULT_RESTARTS;
    };
    // Zero is an answer: leave a failed worker alone.
    c_int::try_from(value)
        .ok()
        .filter(|cap| *cap >= 0)
        .unwrap_or_else(|| {
            log(
                Level::Warn,
                c"index.restart_cap.out_of_range",
                &[(c"action", c"using_default")],
            );
            DEFAULT_RESTARTS
        })
}

fn number(value: c_int) -> CString {
    bounded(value.to_string().into_bytes(), PATH_CAPACITY)
}

/// The files that a journal opened ("S path") and did not close ("D path"),
/// the longest open first. A line without its end was cut by the crash.
fn open_files(journal: &[u8]) -> Vec<CString> {
    let mut open: Vec<CString> = Vec::new();
    for line in journal.split_inclusive(|&byte| byte == b'\n') {
        let Some(line) = line
            .strip_suffix(b"\n")
            .filter(|_| line.len() < LINE_CAPACITY)
        else {
            break;
        };
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let (is_start, path) = match line {
            [b'S', b' ', path @ ..] => (true, path),
            [b'D', b' ', path @ ..] => (false, path),
            _ => continue,
        };
        let Ok(path) = CString::new(path) else { break };
        if path.is_empty() {
            continue;
        }
        let known = open.iter().position(|file| *file == path);
        match known {
            None if is_start => open.push(path),
            Some(index) if !is_start => drop(open.remove(index)),
            _ => {}
        }
    }
    open
}

/// A file of this process that lives as long as the recovery.
struct Scratch(CString);

impl Scratch {
    fn new(suffix: &[u8]) -> Self {
        let directory = native::log_directory().map(CString::into_bytes);
        let name = format!(".supervisor-{}", process::id());
        let mut path = directory.unwrap_or_default();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend(name.as_bytes());
        path.extend(suffix);
        let scratch = Self(bounded(path, PATH_CAPACITY));
        scratch.remove();
        scratch
    }

    fn path(&self) -> std::path::PathBuf {
        native::os_path(&self.0)
    }

    fn remove(&self) {
        let _ = fs::remove_file(self.path());
    }

    /// Add a file and why the next worker must skip it.
    fn append(&self, file: &CStr, phase: &CStr) -> bool {
        let line = [file.to_bytes(), b"\t", phase.to_bytes(), b"\n"].concat();
        File::options()
            .append(true)
            .create(true)
            .open(self.path())
            .is_ok_and(|mut list| list.write_all(&line).is_ok())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_names_the_files_still_open() {
        let journal =
            b"S a.c\nS b c.c\r\nS a.c\nD a.c\nX d\nS \nS e.c\nD none\nS cut";
        assert_eq!(
            open_files(journal),
            [c"b c.c".to_owned(), c"e.c".to_owned()]
        );
        assert!(open_files(b"").is_empty());
        let mut long = b"S a\nS ".to_vec();
        long.extend([b'x'; LINE_CAPACITY]);
        long.extend(b"\nS b\n");
        assert_eq!(open_files(&long), [c"a".to_owned()]);
    }
}
