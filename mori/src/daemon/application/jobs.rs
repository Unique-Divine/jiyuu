//! Index jobs: admission, and the thread that supervises one worker at a time
//! until the job has a result.

use std::ffi::{CStr, CString, c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Write};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::json::{JobArgs, index_route, index_succeeded, same_index_request};
use super::native::*;
use super::server::{App, POLL_MS, SessionHandle, State};
use super::state::{JobId, JobSpec, SessionId};
use super::suspects::{self, Suspects};
use crate::job_recovery::{self, Attempt, Summary};

const DEFAULT_MAX_RESTARTS: u32 = 100;
const MARKER_MAX_BYTES: u64 = 64 * 1024 * 1024;
const FAILURE_MESSAGE_MAX: usize = 1023;

const POLL_ERROR: c_int = -1;
const POLL_TERMINAL: c_int = 1;

const DISPOSITION_SUCCESS: c_int = 1;
const DISPOSITION_RESOURCE_FAILURE: c_int = 2;
const DISPOSITION_CONTAINED_FAILURE: c_int = 3;
const DISPOSITION_UNSAFE_TERMINAL: c_int = 4;

/// `CBM_MCP_INDEX_ASYNC_HINT` in mcp.h.
macro_rules! async_hint {
    () => {
        "Long indexes can exceed an MCP client's per-call deadline: retry with \
         index_repository(repo_path=..., async: true), then poll \
         index_repository(repo_path=..., status: true) until state is \
         succeeded, failed or cancelled."
    };
}
pub(super) use async_hint;

/// Temporary files and worker starts are one at a time.
static TEMPORARY_FILES: Mutex<()> = Mutex::new(());

static FAIL_NEXT_THREAD: AtomicBool = AtomicBool::new(false);
static HOLD_BEFORE_START: AtomicBool = AtomicBool::new(false);
static BACKGROUND_INITIALIZES: AtomicI32 = AtomicI32::new(0);

/// Make the next job thread fail to start, for tests.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_application_fail_next_job_thread_start_for_test() {
    FAIL_NEXT_THREAD.store(true, Ordering::Release);
}

/// Park new job threads before their first check for cancellation, so a test
/// can cancel a job before its worker starts.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_application_hold_job_before_start_for_test(hold: bool) {
    HOLD_BEFORE_START.store(hold, Ordering::Release);
}

/// Completed background initializations. A client can read its `initialize`
/// reply before that work ends, so a test waits for this count to change.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_application_background_initializes_for_test() -> c_int {
    BACKGROUND_INITIALIZES.load(Ordering::Acquire)
}

/// Why a request got no job.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    OptionsConflict,
    Busy,
    /// The project's previous job is still being cancelled.
    Cancelling,
    Unavailable,
}

struct JobStart {
    app: *const App,
    id: JobId,
    spec: Arc<JobSpec>,
}

impl App {
    /// Join the project's active job, or start one. The caller gets one
    /// subscription. It holds the mutex, so nothing can change between its
    /// own checks and the admission.
    pub(super) fn subscribe(
        &self,
        state: &mut State,
        project: &CStr,
        root: &CStr,
        args: &CStr,
    ) -> Result<JobId, Refusal> {
        if self.stopping() {
            return Err(Refusal::Unavailable);
        }
        if let Some(job) = state.active_job(project) {
            if job.cancel_requested {
                return Err(Refusal::Cancelling);
            }
            if !same_args(&job.spec.args, args) {
                return Err(Refusal::OptionsConflict);
            }
            job.subscribers += 1;
            return Ok(job.id);
        }
        if state.active_jobs() >= state.job_limit {
            log(
                Level::Warn,
                c"daemon.index.admission_busy",
                [
                    (c"limit", &c_string(state.job_limit.to_string())),
                    (c"project", project),
                ],
            );
            return Err(Refusal::Busy);
        }
        let spec = Arc::new(JobSpec {
            project: project.to_owned(),
            root: root.to_owned(),
            args: args.to_owned(),
        });
        let id = state.add_job(spec.clone());
        let Some(thread) = self.start_thread(id, spec) else {
            // No thread exists, so take the reservation back.
            state.jobs.retain(|job| job.id != id);
            log(
                Level::Warn,
                c"daemon.index.thread_start_failed",
                [(c"action", c"retry")],
            );
            return Err(Refusal::Unavailable);
        };
        if let Some(job) = state.job(id) {
            job.thread = Some(thread);
        }
        // The thread needs the mutex to publish, so this comes first.
        state.begin_record(project, utc_now());
        Ok(id)
    }

    fn start_thread(&self, id: JobId, spec: Arc<JobSpec>) -> Option<Thread> {
        if FAIL_NEXT_THREAD.swap(false, Ordering::AcqRel) {
            return None;
        }
        let start = Box::into_raw(Box::new(JobStart {
            app: self,
            id,
            spec,
        }))
        .cast();
        // SAFETY: the thread takes over the allocation. It is joined before
        // the application is freed.
        let thread = unsafe { Thread::start(job_thread, start) };
        if thread.is_none() {
            // SAFETY: no thread took it over.
            drop(unsafe { Box::from_raw(start.cast::<JobStart>()) });
        }
        thread
    }

    /// Arguments of an automatic index of a session's root.
    fn automatic_args(&self, root: &CStr) -> Option<CString> {
        let settings = index_settings(self.config)?;
        let args = JobArgs {
            repo_path: root.to_str().ok()?.to_owned(),
            doc_candidates: settings.doc_candidates,
            policy: settings.policy,
            name: None,
            watch: None,
        };
        Some(c_string(args.write()))
    }

    /// Whether the user keeps linked worktrees out of automatic indexing and
    /// this is one.
    fn skips_worktree(
        &self,
        handle: &SessionHandle,
        project: &CStr,
        root: &CStr,
    ) -> bool {
        // SAFETY: the session's server is live, and so is the path.
        let skip = unsafe {
            cbm_mcp_ignore_worktrees_enabled(handle.mcp.as_ref())
                && cbm_git_is_linked_worktree(lend(root))
        };
        if skip {
            log(
                Level::Info,
                c"daemon.autoindex.skipped",
                [(c"project", project), (c"reason", c"linked_worktree")],
            );
        }
        skip
    }

    /// Start or retry the automatic index of a session's project, and bring
    /// its watch up to date. Runs after a request of the session has ended.
    pub(super) fn background_initialize(&self, handle: &SessionHandle) {
        self.background_initialize_session(handle);
        BACKGROUND_INITIALIZES.fetch_add(1, Ordering::Release);
    }

    fn background_initialize_session(&self, handle: &SessionHandle) {
        let owns_background =
            self.lock().session(handle.id).is_some_and(|session| {
                session
                    .context
                    .as_ref()
                    .is_some_and(|context| context.owns_background())
            });
        let (Some(project), Some(root)) = (handle.project(), handle.root())
        else {
            return;
        };
        if !owns_background {
            return;
        }
        let wanted = !db_exists(project)
            // SAFETY: the config lives as long as the application.
            && !self.config.is_null()
            && unsafe {
                cbm_config_get_bool(self.config, c"auto_index".as_ptr(), false)
            }
            && handle.workspace_allowed(c"auto_index_discovery")
            && !self.skips_worktree(handle, project, root)
            && self.within_file_limit(project, root);
        let args = wanted.then(|| self.automatic_args(root));
        self.reap_jobs();
        let mut state = self.lock();
        if self.stopping() || state.request_cancelled(handle.id) {
            return;
        }
        let Some(session) = state.session(handle.id) else {
            return;
        };
        session.background_eligible = true;
        let attempt = session.auto_index_job.is_none()
            && (!session.auto_index_evaluated
                || session.auto_index_retry_pending);
        if attempt {
            session.auto_index_evaluated = true;
            // Settings that cannot be read now can be read later.
            session.auto_index_retry_pending = matches!(args, Some(None));
            if let Some(Some(args)) = args {
                let job = self.subscribe(&mut state, project, root, &args);
                if job.is_err() {
                    log(
                        Level::Warn,
                        c"daemon.autoindex.admission_failed",
                        [(c"project", project), (c"action", c"retry")],
                    );
                }
                if let Some(session) = state.session(handle.id) {
                    session.auto_index_retry_pending = job.is_err();
                    session.auto_index_job = job.ok();
                }
            }
        }
        drop(state);
        self.refresh_watch(&mut self.lock(), handle.id);
    }

    fn within_file_limit(&self, project: &CStr, root: &CStr) -> bool {
        // CBM_MCP_DEFAULT_AUTO_INDEX_LIMIT.
        const DEFAULT_LIMIT: c_int = 50_000;
        let mut files = -1;
        // SAFETY: the config lives as long as the application, and C writes
        // the count.
        let (limit, within) = unsafe {
            let limit = cbm_config_get_int(
                self.config,
                c"auto_index_limit".as_ptr(),
                DEFAULT_LIMIT,
            );
            let within = cbm_mcp_auto_index_within_file_limit(
                lend(root),
                limit,
                &mut files,
            );
            (limit, within)
        };
        if !within {
            let reason = if files >= 0 {
                c"too_many_files"
            } else {
                c"unsafe_or_unavailable_path"
            };
            log(
                Level::Warn,
                c"daemon.autoindex.skipped",
                [
                    (c"project", project),
                    (c"reason", reason),
                    (c"files", &c_string(files.to_string())),
                    (c"limit", &c_string(limit.to_string())),
                ],
            );
        }
        within
    }

    /// A finished job frees its project and a slot. Admit the automatic
    /// indexes that waited for either, so that an idle session does not have
    /// to send another request to get its project indexed.
    fn retry_automatic_indexes(&self, state: &mut State) {
        if self.stopping() {
            return;
        }
        let waiting: Vec<SessionId> = state
            .sessions
            .iter()
            .filter(|session| {
                session.auto_index_retry_pending
                    && session.auto_index_job.is_none()
                    && !session.cancelled
                    && session.context.is_some()
            })
            .map(|session| session.id)
            .collect();
        for id in waiting {
            let Some(session) = state.session(id) else {
                continue;
            };
            let handle = session.handle.get();
            let (Some(project), Some(root)) = (handle.project(), handle.root())
            else {
                session.auto_index_retry_pending = false;
                continue;
            };
            if !handle.workspace_allowed(c"auto_index_retry")
                || db_exists(project)
                || self.skips_worktree(handle, project, root)
            {
                session.auto_index_retry_pending = false;
                self.refresh_watch(state, id);
                continue;
            }
            let Some(args) = self.automatic_args(root) else {
                continue;
            };
            match self.subscribe(state, project, root, &args) {
                Ok(job) => {
                    if let Some(session) = state.session(id) {
                        session.auto_index_job = Some(job);
                        session.auto_index_retry_pending = false;
                    }
                    log(
                        Level::Info,
                        c"daemon.autoindex.admission_retried",
                        [(c"project", project)],
                    );
                }
                // No other project fits until another job ends.
                Err(Refusal::Busy) => break,
                Err(_) => {}
            }
        }
    }
}

fn same_args(left: &CStr, right: &CStr) -> bool {
    same_index_request(left.to_bytes(), right.to_bytes(), |path| {
        normalize_separators(path.as_bytes())
    })
}

/// The job registry's equality of index arguments, for tests.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_index_args_equal_for_test(
    left: *const std::ffi::c_char,
    right: *const std::ffi::c_char,
) -> bool {
    // SAFETY: the test lends null or live strings.
    match unsafe { (borrow(left), borrow(right)) } {
        (Some(left), Some(right)) => same_args(left, right),
        _ => false,
    }
}

unsafe extern "C" fn job_thread(start: *mut c_void) -> *mut c_void {
    // SAFETY: the thread owns its start data, and the application outlives
    // every job thread.
    let (app, id) = unsafe {
        let start = Box::from_raw(start.cast::<JobStart>());
        let app = &*start.app;
        while HOLD_BEFORE_START.load(Ordering::Acquire) {
            sleep_ms(1);
        }
        Run::new(app, start.id, start.spec).run();
        (app, start.id)
    };
    flush_memory_counters();
    if let Some(job) = app.lock().job(id) {
        job.thread_done = true;
    }
    ptr::null_mut()
}

/// How the first or a later attempt ended.
enum Verdict {
    /// The worker answered, with an index or with the reason for none.
    Answered,
    /// The worker did not start, or must not run again.
    Stopped,
    Cancelled,
    /// A contained crash or hang. One file may be to blame.
    Recoverable,
}

/// What one job thread knows. Its listed job is the reservation that joins
/// equal requests and keeps other writes to the project away. The worker is
/// the only owner of the project's OS lock, so this thread never takes it.
struct Run<'a> {
    app: &'a App,
    id: JobId,
    spec: Arc<JobSpec>,
    /// The origin of a duration limit: the first attempt.
    started_ms: Option<u64>,
    /// What a resource failure is reported against, over all attempts.
    facts: RequestFacts,
    response: Option<CString>,
    successful: bool,
    unsafe_terminal: bool,
    last_result: Option<Box<WorkerResult>>,
    last_log: Option<CString>,
    /// The outcome of the last recoverable attempt.
    failure: c_int,
}

impl<'a> Run<'a> {
    fn new(app: &'a App, id: JobId, spec: Arc<JobSpec>) -> Self {
        Self {
            app,
            id,
            spec,
            started_ms: None,
            facts: RequestFacts::default(),
            response: None,
            successful: false,
            unsafe_terminal: false,
            last_result: None,
            last_log: None,
            failure: 0,
        }
    }

    fn cancel_requested(&self) -> bool {
        let mut state = self.app.lock();
        self.app.stopping()
            || state.job(self.id).is_none_or(|job| job.cancel_requested)
    }

    fn mark_cancelled(&mut self) {
        self.last_result = Some(Box::new(WorkerResult::cancelled()));
        self.last_log = None;
        self.unsafe_terminal = true;
    }

    /// False when the job is cancelled first.
    fn wait_for_mutations(&self) -> bool {
        loop {
            if self.cancel_requested() {
                return false;
            }
            if !self.app.lock().mutation_conflicts(&self.spec.project) {
                return true;
            }
            sleep_ms(POLL_MS);
        }
    }

    fn run(mut self) {
        let app = self.app;
        let spec = self.spec.clone();
        let project = spec.project.as_c_str();
        let repair = app.repair_enabled && app.lock().permanent;
        let observe = app.observe_repair;
        let mut before = None;
        if !self.wait_for_mutations() {
            self.mark_cancelled();
        } else {
            if repair || observe {
                before = read_generation(project);
            }
            match self.attempt(None, None) {
                Verdict::Cancelled => self.mark_cancelled(),
                Verdict::Recoverable => self.recover(),
                Verdict::Answered | Verdict::Stopped => {}
            }
        }
        let successful = self.successful;
        let after = (successful && (repair || (observe && before.is_some())))
            .then(|| read_generation(project))
            .flatten();
        let changed = after.is_some() && before != after;
        let repair_needed = repair && changed;
        let mut retry = repair && successful && after.is_none();
        if self.publish(repair_needed) {
            app.drain_repairs(project);
        } else if !repair_needed && successful && !app.stopping() {
            retry |= app.reconcile_after(project, repair);
        }
        if retry {
            app.request_recovery();
        }
        if let Some(generation) = after.filter(|_| observe && changed) {
            app.report_stale_clients(project, &generation);
        }
    }

    /// Run one worker to its end and take in the result.
    fn attempt(
        &mut self,
        marker: Option<&CStr>,
        quarantine: Option<&CStr>,
    ) -> Verdict {
        if self.cancel_requested() {
            return Verdict::Cancelled;
        }
        let budget = self.worker_budget();
        let started_ms = *self.started_ms.get_or_insert_with(|| {
            let now = cbm_index_worker_now_ms();
            // Only a worker limit can end in a report that needs the facts.
            if policy_from_args(&self.spec.args)
                .is_ok_and(|policy| policy.limits_workers())
            {
                // SAFETY: C reads the live arguments and fills the facts.
                unsafe {
                    cbm_mcp_index_request_facts_begin(
                        lend(&self.spec.args),
                        &mut self.facts,
                    );
                }
            }
            now
        });
        let Some((result, log)) =
            self.supervise(marker, quarantine, budget, started_ms)
        else {
            return if self.cancel_requested() {
                Verdict::Cancelled
            } else {
                Verdict::Stopped
            };
        };
        self.consume(result, log)
    }

    /// The memory one worker started now may use. The share is logged, so a
    /// memory failure can be read against what the worker really had.
    fn worker_budget(&self) -> usize {
        const MB: usize = 1024 * 1024;
        let state = self.app.lock();
        // SAFETY: reads a counter.
        let cached = unsafe { cbm_graph_mem_cached_bytes() };
        let (slice, active) = state.memory_slice(cached);
        let aggregate = state.memory_budget;
        drop(state);
        if slice > 0 {
            log(
                Level::Info,
                c"daemon.index.worker_budget",
                [
                    (c"project", &self.spec.project),
                    (c"active_jobs", &c_string(active.to_string())),
                    (c"aggregate_mb", &c_string((aggregate / MB).to_string())),
                    (c"slice_mb", &c_string((slice / MB).to_string())),
                ],
            );
        }
        slice
    }

    /// Start a worker, wait for it, and copy its result and log path. `None`
    /// when it did not start. The mutex is free for every worker operation.
    fn supervise(
        &self,
        marker: Option<&CStr>,
        quarantine: Option<&CStr>,
        budget: usize,
        started_ms: u64,
    ) -> Option<(Option<Finished>, Option<CString>)> {
        let ops = &self.app.worker_ops;
        let (start, poll, cancel, log_path, destroy) = (
            ops.start?,
            ops.poll?,
            ops.cancel?,
            ops.log_path?,
            ops.destroy?,
        );
        let context = ops.context;
        let mut worker = ptr::null_mut();
        // SAFETY: the operations and their context live as long as the
        // application. This thread is the worker's only owner from start to
        // destroy, and copies the borrowed result and path before that.
        unsafe {
            let started = {
                let _one_at_a_time = TEMPORARY_FILES
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                start(
                    context,
                    lend(&self.spec.args),
                    budget,
                    lend_optional(marker),
                    lend_optional(quarantine),
                    started_ms,
                    &mut worker,
                )
            };
            if started != 0 || worker.is_null() {
                return None;
            }
            if let Some(job) = self.app.lock().job(self.id) {
                job.worker_started = true;
            }
            if self.cancel_requested() {
                cancel(context, worker);
            }
            let mut result = ptr::null();
            loop {
                let state = poll(context, worker, &mut result);
                if state == POLL_TERMINAL {
                    break;
                }
                if self.cancel_requested() || state == POLL_ERROR {
                    cancel(context, worker);
                }
                sleep_ms(POLL_MS);
            }
            let finished = result.as_ref().map(Finished::copy);
            let log = borrow(log_path(context, worker))
                .filter(|path| !path.is_empty())
                .map(CStr::to_owned);
            let cancelled = self.cancel_requested();
            destroy(context, worker);
            let finished = if cancelled {
                Some(Finished::cancelled(finished))
            } else {
                finished
            };
            Some((finished, log))
        }
    }

    fn consume(
        &mut self,
        mut finished: Option<Finished>,
        log: Option<CString>,
    ) -> Verdict {
        if self.cancel_requested() {
            finished = Some(Finished::cancelled(finished));
        }
        self.last_log = log;
        let Some(Finished { result, response }) = finished else {
            self.last_result = None;
            return Verdict::Stopped;
        };
        // SAFETY: the result is live and points to the response kept beside
        // it. C returns an owned response or null.
        let disposition = unsafe {
            let disposition = cbm_mcp_supervised_result_disposition(0, &*result);
            cbm_mcp_index_request_facts_record(&mut self.facts, &*result);
            if disposition == DISPOSITION_RESOURCE_FAILURE {
                self.response =
                    CText::new(cbm_mcp_index_worker_resource_response(
                        lend(&self.spec.args),
                        &*result,
                        &self.facts,
                    ))
                    .map(|text| text.as_c_str().to_owned());
            }
            disposition
        };
        let result = self.last_result.insert(result);
        result.response = ptr::null_mut();
        match disposition {
            DISPOSITION_SUCCESS => {
                self.successful = response
                    .as_ref()
                    .is_some_and(|text| index_succeeded(text.to_bytes()));
                self.response = response;
                Verdict::Answered
            }
            DISPOSITION_UNSAFE_TERMINAL => {
                self.unsafe_terminal = true;
                Verdict::Stopped
            }
            DISPOSITION_CONTAINED_FAILURE
                if matches!(result.outcome, OUTCOME_CRASH | OUTCOME_HANG) =>
            {
                self.failure = result.outcome;
                Verdict::Recoverable
            }
            _ => Verdict::Stopped,
        }
    }

    /// Find the file that ends the worker, by retrying with a marker of open
    /// files, and index the rest without it.
    fn recover(&mut self) {
        if self.cancel_requested() {
            self.mark_cancelled();
            return;
        }
        let Some(files) = RecoveryFiles::create() else {
            return;
        };
        log(
            Level::Debug,
            c"daemon.index.recovery_driver",
            [(c"implementation", c"rust")],
        );
        let mut recovery = Recovery {
            run: self,
            files: &files,
            previous: None,
            quarantined: 0,
        };
        job_recovery::recover(&mut recovery, max_restarts());
    }

    fn failure_response(&self) -> Option<CString> {
        let mut message = Vec::new();
        let unavailable = c"unavailable";
        let log = self.last_log.as_deref();
        let mut add = |part: &[u8]| message.extend_from_slice(part);
        fn or<'t>(text: &'t [u8], fallback: &'t [u8]) -> &'t [u8] {
            if text.is_empty() { fallback } else { text }
        }
        match self.last_result.as_deref() {
            Some(result) if result.cancellation_requested => add(concat!(
                "index operation cancelled before completion (its last \
                 waiting client disconnected or the daemon stopped). ",
                async_hint!()
            )
            .as_bytes()),
            Some(result)
                if result.supervision_failed || !result.tree_quiesced =>
            {
                add(b"index worker containment failed (");
                add(outcome_name(result.outcome).to_bytes());
                add(b"); inspect log: ");
                add(log.unwrap_or(unavailable).to_bytes());
            }
            Some(result) if result.response_missing => {
                if result.response_rejected {
                    add(b"index worker returned an incomplete or invalid tool response. Last phase reached: ");
                } else {
                    add(b"index worker exited cleanly (exit 0) without writing a \
                      response; the index was not published; last phase \
                      reached: ");
                }
                add(or(array_text(&result.last_phase), b"unknown"));
                add(b"; inspect log: ");
                add(match log {
                    Some(log) => log.to_bytes(),
                    None => or(
                        array_text(&result.worker_log),
                        unavailable.to_bytes(),
                    ),
                });
            }
            result
                if result.is_none_or(|result| {
                    result.outcome == OUTCOME_EXIT_NONZERO
                }) && own_binary_gone() =>
            {
                add(b"this daemon cannot index because its own binary was \
                      removed or replaced, usually by an upgrade. Run `mori \
                      daemon stop`, then retry.");
            }
            None => add(b"index worker could not be started"),
            Some(result) => {
                add(b"index worker ended with ");
                add(outcome_name(result.outcome).to_bytes());
                add(format!(
                    " (exit={}, signal={}); inspect log: ",
                    result.exit_code, result.term_signal
                )
                .as_bytes());
                add(log.unwrap_or(unavailable).to_bytes());
            }
        }
        message.truncate(FAILURE_MESSAGE_MAX);
        tool_result(&c_string(message), true)
            .map(|text| text.as_c_str().to_owned())
    }

    /// Give the result to everyone who waits for it. Returns true when this
    /// thread has to run the provider repairs.
    fn publish(mut self, repair_needed: bool) -> bool {
        let app = self.app;
        let spec = self.spec.clone();
        let response = self.response.take().or_else(|| self.failure_response());
        let successful = self.successful;
        let cancelled = self
            .last_result
            .as_ref()
            .is_some_and(|result| result.cancellation_requested);
        let (level, status) = match (successful, cancelled) {
            (true, _) => (Level::Info, c"indexed"),
            (false, true) => (Level::Warn, c"cancelled"),
            (false, false) => (Level::Error, c"failed"),
        };
        let route = response
            .as_ref()
            .and_then(|reply| index_route(reply.to_bytes()))
            .map_or_else(|| c"none".to_owned(), c_string);
        log(
            level,
            c"daemon.index.result",
            [
                (c"project", &spec.project),
                (c"path", &spec.root),
                (c"status", status),
                (c"route", &route),
            ],
        );
        let inputs_moved = successful
            && db_path(&spec.project)
                .and_then(|path| Snapshot::open(&path).ok())
                .is_some_and(|snapshot| {
                    let moved = snapshot.inputs_moved(&spec.project);
                    snapshot.close();
                    moved
                });
        let mut state = app.lock();
        let mut watch_owners = Vec::new();
        if let Some(job) = state.job(self.id) {
            job.response = response.map(Arc::new);
            job.successful = successful;
            job.cancelled = cancelled;
            job.terminal = true;
            watch_owners = std::mem::take(&mut job.watch_owners);
        }
        let drain = !app.stopping()
            && state.permanent
            && repair_needed
            && state.queue_repair(self.id);
        if successful {
            for owner in watch_owners {
                app.register_watch(
                    &mut state,
                    owner.session,
                    &spec.project,
                    &spec.root,
                    Some(&spec.args),
                );
            }
        }
        state.finish_record(self.id, utc_now());
        if let Some(job) = state.job(self.id)
            && std::mem::take(&mut job.async_owned)
        {
            job.unsubscribe();
        }
        let owners: Vec<SessionId> = state
            .sessions
            .iter()
            .filter(|session| session.auto_index_job == Some(self.id))
            .map(|session| session.id)
            .collect();
        for owner in owners {
            if let Some(session) = state.session(owner) {
                session.auto_index_job = None;
            }
            state.unsubscribe(self.id);
            if successful {
                app.refresh_watch(&mut state, owner);
            }
        }
        if successful && !app.watcher.is_null() {
            // SAFETY: the watcher lives as long as the application.
            unsafe {
                cbm_watcher_indexed(
                    app.watcher,
                    lend(&spec.project),
                    inputs_moved,
                );
            }
        }
        app.retry_automatic_indexes(&mut state);
        drain
    }
}

/// A worker result with the response it points to.
struct Finished {
    result: Box<WorkerResult>,
    response: Option<CString>,
}

impl Finished {
    fn copy(result: &WorkerResult) -> Self {
        // SAFETY: a terminal result holds null or a live string.
        let response = unsafe { borrow(result.response) }.map(CStr::to_owned);
        let mut result = Box::new(result.clone());
        result.response = lend_optional(response.as_deref()).cast_mut();
        Self { result, response }
    }

    fn cancelled(finished: Option<Self>) -> Self {
        let mut finished = finished.unwrap_or_else(|| Self {
            result: Box::new(WorkerResult::cancelled()),
            response: None,
        });
        finished.result.cancellation_requested = true;
        finished
    }
}

fn max_restarts() -> u32 {
    env(c"CBM_INDEX_MAX_RESTARTS")
        .and_then(|value| {
            value.to_str().ok()?.trim_ascii_start().parse::<i32>().ok()
        })
        .and_then(|value| u32::try_from(value).ok())
        .filter(|&value| value > 0)
        .unwrap_or(DEFAULT_MAX_RESTARTS)
}

/// The marker of open files and the list of files to leave out. Both are
/// deleted when the recovery ends.
struct RecoveryFiles {
    marker: TemporaryFile,
    quarantine: TemporaryFile,
}

struct TemporaryFile(CString);

impl RecoveryFiles {
    fn create() -> Option<Self> {
        let _one_at_a_time = TEMPORARY_FILES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(Self {
            marker: TemporaryFile(recovery_file("marker")?),
            quarantine: TemporaryFile(recovery_file("quarantine")?),
        })
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(file_path(&self.0));
    }
}

struct Recovery<'r, 'a> {
    run: &'r mut Run<'a>,
    files: &'r RecoveryFiles,
    /// The files that were open when the attempt before ended.
    previous: Option<Vec<Vec<u8>>>,
    quarantined: usize,
}

impl Recovery<'_, '_> {
    fn suspects(&self) -> Suspects {
        let path = file_path(&self.files.marker.0);
        let small = fs::metadata(path)
            .is_ok_and(|marker| marker.len() <= MARKER_MAX_BYTES);
        match File::open(path) {
            Ok(marker) if small => suspects::read(
                BufReader::new(marker),
                suspects::MAX_OPEN,
                || self.run.cancel_requested(),
            ),
            _ => Suspects::Unknown,
        }
    }

    /// Leave a file out of the next attempts.
    fn quarantine(&self, path: &[u8], phase: &str) -> bool {
        let write = |line: Vec<u8>| {
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(file_path(&self.files.quarantine.0))?
                .write_all(&line)
        };
        suspects::quarantine_line(path, phase)
            .is_some_and(|line| write(line).is_ok())
    }
}

impl job_recovery::Recovery for Recovery<'_, '_> {
    fn cancel_requested(&mut self) -> bool {
        self.run.cancel_requested()
    }

    fn mark_cancelled(&mut self) {
        self.run.mark_cancelled();
    }

    fn clear_marker(&mut self) -> bool {
        File::create(file_path(&self.files.marker.0)).is_ok()
    }

    fn attempt(&mut self) -> Attempt {
        let files = self.files;
        match self
            .run
            .attempt(Some(&files.marker.0), Some(&files.quarantine.0))
        {
            Verdict::Cancelled => Attempt::Cancelled,
            Verdict::Recoverable => Attempt::Retry,
            Verdict::Answered | Verdict::Stopped => Attempt::Stop,
        }
    }

    /// A file that was open when two attempts in a row ended is to blame.
    fn record_suspects(&mut self, index: u32) -> bool {
        let unattributable = || {
            log(
                Level::Warn,
                c"daemon.index.recovery_unattributable",
                [(c"action", c"stop")],
            );
            false
        };
        let suspects = self.suspects();
        if suspects == Suspects::Cancelled || self.run.cancel_requested() {
            self.run.mark_cancelled();
            return false;
        }
        let Suspects::Open(open) = suspects else {
            return unattributable();
        };
        if let Some(previous) = &self.previous {
            let Some(pick) = open.iter().find(|path| previous.contains(path))
            else {
                return unattributable();
            };
            let phase = if self.run.failure == OUTCOME_HANG {
                "hang"
            } else {
                "crash"
            };
            let path = c_string(&pick[..]);
            if !self.quarantine(pick, phase) {
                log(
                    Level::Warn,
                    c"daemon.index.quarantine_write_fail",
                    [(c"path", &path)],
                );
                return false;
            }
            self.quarantined += 1;
            log(
                Level::Warn,
                c"daemon.index.file_quarantined",
                [
                    (c"path", &path),
                    (c"outcome", &c_string(phase)),
                    (c"attempt", &c_string((index + 1).to_string())),
                ],
            );
        }
        self.previous = Some(open);
        true
    }

    fn finish_attempts(&mut self) -> Summary {
        self.previous = None;
        Summary {
            has_response: self.run.response.is_some(),
            unsafe_terminal: self.run.unsafe_terminal,
            quarantined: self.quarantined > 0,
        }
    }

    /// The restarts are used up. Index without the files found so far.
    fn try_partial(&mut self) {
        match self.run.attempt(None, Some(&self.files.quarantine.0)) {
            Verdict::Cancelled => self.run.mark_cancelled(),
            Verdict::Answered => log(
                Level::Warn,
                c"daemon.index.recovery_partial",
                [(c"quarantined", &c_string(self.quarantined.to_string()))],
            ),
            _ => {}
        }
    }
}
