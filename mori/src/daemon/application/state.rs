//! Everything the application mutex guards, and the rules that need nothing
//! else: who owns a job, when it is cancelled, and when it can be reaped.
//!
//! Lists keep the newest entry first.

use std::ffi::{CStr, CString};
use std::sync::Arc;

use super::json::{WatchOptions, result_summary};
use super::wire::PROFILE_ALL;

pub(super) type SessionId = u64;
pub(super) type WatchId = u64;
pub(super) type JobId = u64;
pub(super) type MutationId = u64;

/// No request, or no cancellation.
pub(super) const NO_TOKEN: u64 = 0;

/// The context a client sets once, before anything else.
#[derive(Clone)]
pub(super) struct Context {
    pub(super) profile: u8,
    pub(super) event: Option<CString>,
    pub(super) dialect: Option<CString>,
}

impl Context {
    /// Only an unrestricted MCP session owns watches and background work.
    pub(super) fn owns_background(&self) -> bool {
        self.profile == PROFILE_ALL
            && self.event.is_none()
            && self.dialect.is_none()
    }
}

pub(super) struct Session<H> {
    pub(super) id: SessionId,
    /// What the runtime and the MCP server hold for this session.
    pub(super) handle: H,
    pub(super) context: Option<Context>,
    pub(super) cancelled: bool,
    pub(super) request_active: bool,
    pub(super) active_token: u64,
    pub(super) cancel_token: u64,
    pub(super) watches: Vec<WatchId>,
    /// The job a synchronous request waits for, with its subscription.
    pub(super) active_job: Option<JobId>,
    /// The automatic index job this session subscribes to.
    pub(super) auto_index_job: Option<JobId>,
    pub(super) auto_index_evaluated: bool,
    pub(super) auto_index_retry_pending: bool,
    pub(super) background_eligible: bool,
    pub(super) pending_background_initialize: bool,
}

impl<H> Session<H> {
    pub(super) fn new(id: SessionId, handle: H) -> Self {
        Self {
            id,
            handle,
            context: None,
            cancelled: false,
            request_active: false,
            active_token: NO_TOKEN,
            cancel_token: NO_TOKEN,
            watches: Vec::new(),
            active_job: None,
            auto_index_job: None,
            auto_index_evaluated: false,
            auto_index_retry_pending: false,
            background_eligible: false,
            pending_background_initialize: false,
        }
    }

    pub(super) fn request_cancelled(&self) -> bool {
        self.cancelled
            || (self.request_active
                && self.active_token != NO_TOKEN
                && self.cancel_token == self.active_token)
    }
}

pub(super) struct Watch {
    pub(super) id: WatchId,
    pub(super) project: CString,
    pub(super) root: CString,
    pub(super) options: WatchOptions,
    pub(super) named: bool,
    pub(super) subscribers: usize,
}

/// What a job indexes. It never changes, so the job thread shares it.
pub(super) struct JobSpec {
    pub(super) project: CString,
    pub(super) root: CString,
    pub(super) args: CString,
}

/// A session that gets the job's project watched if the job succeeds.
pub(super) struct WatchOwner {
    pub(super) session: SessionId,
    /// An async request keeps its interest when a synchronous one is
    /// cancelled.
    pub(super) is_async: bool,
}

pub(super) struct Job<T> {
    pub(super) id: JobId,
    pub(super) spec: Arc<JobSpec>,
    pub(super) thread: Option<T>,
    pub(super) response: Option<Arc<CString>>,
    pub(super) subscribers: usize,
    pub(super) watcher_waiters: usize,
    pub(super) thread_done: bool,
    pub(super) terminal: bool,
    pub(super) successful: bool,
    pub(super) cancelled: bool,
    pub(super) cancel_requested: bool,
    pub(super) repair_pending: bool,
    /// An async request holds one subscription on the application's behalf
    /// until the job ends, so the job outlives that request and its session.
    pub(super) async_owned: bool,
    pub(super) worker_started: bool,
    pub(super) watch_owners: Vec<WatchOwner>,
}

impl<T> Job<T> {
    pub(super) fn unsubscribe(&mut self) {
        if self.subscribers == 0 {
            return;
        }
        self.subscribers -= 1;
        if self.subscribers == 0 && !self.terminal {
            self.cancel_requested = true;
        }
    }

    fn released(&self) -> bool {
        self.thread_done && self.subscribers == 0 && self.watcher_waiters == 0
    }
}

/// The last known outcome of a project's index, kept after its job is reaped
/// so a status request can still answer.
pub(super) struct Record {
    project: CString,
    pub(super) state: &'static str,
    pub(super) is_async: bool,
    /// A synchronous caller gave up before its index finished. The next call
    /// for the project carries the advice to use async.
    pub(super) cut_short: bool,
    pub(super) started_at: String,
    pub(super) finished_at: String,
    pub(super) error: Option<String>,
}

pub(super) struct Mutation<L> {
    pub(super) id: MutationId,
    pub(super) project: CString,
    pub(super) lease: Option<L>,
    pub(super) releasing: bool,
}

/// The thread that retries deferred provider repairs.
pub(super) struct Recovery<T> {
    pub(super) thread: Option<T>,
    pub(super) done: bool,
    pub(super) requested: bool,
}

/// `H` is a session handle, `T` a job thread and `L` a project lock lease.
pub(super) struct State<H, T, L> {
    pub(super) sessions: Vec<Session<H>>,
    pub(super) watches: Vec<Watch>,
    pub(super) jobs: Vec<Job<T>>,
    /// The exact live sessions a watcher-triggered job belongs to.
    pub(super) watch_jobs: Vec<(SessionId, JobId)>,
    pub(super) mutations: Vec<Mutation<L>>,
    records: Vec<Record>,
    pub(super) job_limit: usize,
    pub(super) memory_budget: usize,
    /// A permanent application outlives its last session.
    pub(super) permanent: bool,
    pub(super) named_watch_mode: bool,
    pub(super) repair_draining: bool,
    pub(super) recovery: Recovery<T>,
    last_id: u64,
}

fn project_keys_conflict(left: &CStr, right: &CStr) -> bool {
    left == right || left == c"*" || right == c"*"
}

impl<H, T, L> State<H, T, L> {
    pub(super) fn new(job_limit: usize, memory_budget: usize) -> Self {
        Self {
            sessions: Vec::new(),
            watches: Vec::new(),
            jobs: Vec::new(),
            watch_jobs: Vec::new(),
            mutations: Vec::new(),
            records: Vec::new(),
            job_limit,
            memory_budget,
            permanent: false,
            named_watch_mode: false,
            repair_draining: false,
            recovery: Recovery {
                thread: None,
                done: false,
                requested: false,
            },
            last_id: 0,
        }
    }

    pub(super) fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    pub(super) fn session(&mut self, id: SessionId) -> Option<&mut Session<H>> {
        self.sessions.iter_mut().find(|session| session.id == id)
    }

    /// A session that is gone counts as cancelled.
    pub(super) fn request_cancelled(&mut self, id: SessionId) -> bool {
        self.session(id)
            .is_none_or(|session| session.request_cancelled())
    }

    pub(super) fn other_live_session(&self, id: SessionId) -> bool {
        self.sessions
            .iter()
            .any(|session| session.id != id && !session.cancelled)
    }

    pub(super) fn job(&mut self, id: JobId) -> Option<&mut Job<T>> {
        self.jobs.iter_mut().find(|job| job.id == id)
    }

    /// Terminal jobs stay listed while their waiters copy the response. A
    /// later request never joins one.
    pub(super) fn active_job(&mut self, project: &CStr) -> Option<&mut Job<T>> {
        self.jobs
            .iter_mut()
            .find(|job| !job.terminal && *job.spec.project == *project)
    }

    pub(super) fn active_jobs(&self) -> usize {
        self.jobs.iter().filter(|job| !job.terminal).count()
    }

    pub(super) fn unsubscribe(&mut self, id: JobId) {
        if let Some(job) = self.job(id) {
            job.unsubscribe();
        }
    }

    pub(super) fn cancel_jobs(&mut self) {
        for job in self.jobs.iter_mut().filter(|job| !job.terminal) {
            job.cancel_requested = true;
        }
    }

    pub(super) fn add_job(&mut self, spec: Arc<JobSpec>) -> JobId {
        let id = self.next_id();
        self.jobs.insert(
            0,
            Job {
                id,
                spec,
                thread: None,
                response: None,
                subscribers: 1,
                watcher_waiters: 0,
                thread_done: false,
                terminal: false,
                successful: false,
                cancelled: false,
                cancel_requested: false,
                repair_pending: false,
                async_owned: false,
                worker_started: false,
                watch_owners: Vec::new(),
            },
        );
        id
    }

    /// Remove one job that nothing waits for. The caller joins its thread.
    pub(super) fn take_finished_job(&mut self) -> Option<Job<T>> {
        let at = self
            .jobs
            .iter()
            .position(|job| job.released() && !job.repair_pending)?;
        Some(self.jobs.remove(at))
    }

    /// Whether every operation has ended, for shutdown.
    pub(super) fn quiescent(&self) -> bool {
        self.mutations.is_empty()
            && (self.recovery.thread.is_none() || self.recovery.done)
            && !self.sessions.iter().any(|session| session.request_active)
            && self.jobs.iter().all(Job::released)
    }

    /// The memory one worker started now may use: what the resident graph
    /// cache leaves of the budget, split over the active jobs. A job gets at
    /// least one byte, because zero would mean "no cap".
    pub(super) fn memory_slice(&self, cached: usize) -> (usize, usize) {
        let active = self.active_jobs().max(1);
        if self.memory_budget == 0 {
            return (0, active);
        }
        let available = self.memory_budget.saturating_sub(cached).max(active);
        (available / active, active)
    }

    pub(super) fn mutation_conflicts(&self, project: &CStr) -> bool {
        self.mutations
            .iter()
            .any(|mutation| project_keys_conflict(&mutation.project, project))
    }

    pub(super) fn job_reserves(&self, project: &CStr) -> bool {
        self.jobs.iter().any(|job| {
            !job.terminal && project_keys_conflict(&job.spec.project, project)
        })
    }

    pub(super) fn add_mutation(&mut self, project: &CStr) -> MutationId {
        let id = self.next_id();
        self.mutations.insert(
            0,
            Mutation {
                id,
                project: project.to_owned(),
                lease: None,
                releasing: false,
            },
        );
        id
    }

    pub(super) fn remove_mutation(&mut self, id: MutationId) {
        self.mutations.retain(|mutation| mutation.id != id);
    }

    pub(super) fn watch(&mut self, project: &CStr) -> Option<&mut Watch> {
        self.watches
            .iter_mut()
            .find(|watch| *watch.project == *project)
    }

    pub(super) fn watch_by_id(&mut self, id: WatchId) -> Option<&mut Watch> {
        self.watches.iter_mut().find(|watch| watch.id == id)
    }

    /// Drop a watch, every membership in it, and the hold those sessions have
    /// on its watcher job. The caller ends the physical watch.
    pub(super) fn take_watch(&mut self, id: WatchId) -> Option<Watch> {
        let at = self.watches.iter().position(|watch| watch.id == id)?;
        let watch = self.watches.remove(at);
        let mut members = Vec::new();
        for session in &mut self.sessions {
            if let Some(at) = session.watches.iter().position(|&own| own == id) {
                session.watches.remove(at);
                members.push(session.id);
            }
        }
        for session in members {
            self.leave_watch_jobs(
                session,
                Some((watch.project.as_c_str(), watch.root.as_c_str())),
            );
        }
        Some(watch)
    }

    fn holds_watch_job(&self, session: SessionId, job: JobId) -> bool {
        self.watch_jobs.contains(&(session, job))
    }

    /// Give a session that joins a watch its share of a watcher job already
    /// running for it. Without it, the older owners leaving would cancel the
    /// job this session expects.
    pub(super) fn join_running_watch_job(
        &mut self,
        session: SessionId,
        project: &CStr,
        root: &CStr,
    ) {
        let Some(job) = self
            .active_job(project)
            .filter(|job| job.watcher_waiters > 0 && *job.spec.root == *root)
            .map(|job| job.id)
        else {
            return;
        };
        if !self.holds_watch_job(session, job) {
            self.watch_jobs.insert(0, (session, job));
            if let Some(job) = self.job(job) {
                job.subscribers += 1;
            }
        }
    }

    /// Subscribe every live session of a watch to its job. Returns how many
    /// sessions own the job this way.
    pub(super) fn join_watch_owners(
        &mut self,
        watch: WatchId,
        job: JobId,
    ) -> usize {
        let owners: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|session| {
                !session.cancelled
                    && session.context.is_some()
                    && session.watches.contains(&watch)
            })
            .map(|session| session.id)
            .collect();
        for &session in &owners {
            if !self.holds_watch_job(session, job) {
                self.watch_jobs.insert(0, (session, job));
                if let Some(job) = self.job(job) {
                    job.subscribers += 1;
                }
            }
        }
        owners.len()
    }

    /// Release a session's hold on watcher jobs, for one watch or for all.
    pub(super) fn leave_watch_jobs(
        &mut self,
        session: SessionId,
        watch: Option<(&CStr, &CStr)>,
    ) {
        let jobs = &mut self.jobs;
        self.watch_jobs.retain(|&(owner, id)| {
            let Some(job) = jobs.iter_mut().find(|job| job.id == id) else {
                return false;
            };
            let matches = watch.is_none_or(|(project, root)| {
                *job.spec.project == *project && *job.spec.root == *root
            });
            if owner != session || !matches {
                return true;
            }
            job.unsubscribe();
            false
        });
    }

    /// Release every session's hold on one watcher job.
    pub(super) fn end_watch_job(&mut self, id: JobId) {
        let before = self.watch_jobs.len();
        self.watch_jobs.retain(|&(_, job)| job != id);
        for _ in self.watch_jobs.len()..before {
            self.unsubscribe(id);
        }
    }

    /// Record that a session wants the job's project watched afterwards.
    pub(super) fn want_watch(
        &mut self,
        job: JobId,
        session: SessionId,
        is_async: bool,
    ) {
        let Some(job) = self.job(job) else { return };
        match job
            .watch_owners
            .iter_mut()
            .find(|owner| owner.session == session)
        {
            Some(owner) => owner.is_async |= is_async,
            None => job.watch_owners.insert(0, WatchOwner { session, is_async }),
        }
    }

    /// Forget that wish. For one job, an async request keeps it.
    pub(super) fn drop_watch_wish(
        &mut self,
        session: SessionId,
        target: Option<JobId>,
    ) {
        for job in &mut self.jobs {
            if target.is_none_or(|target| target == job.id) {
                job.watch_owners.retain(|owner| {
                    owner.session != session
                        || (target.is_some() && owner.is_async)
                });
            }
        }
    }

    /// Drop the synchronous wait of a session, if it has one, and remember
    /// that its index was cut short.
    pub(super) fn abandon_active_job(&mut self, session: SessionId) {
        let Some(id) = self
            .session(session)
            .and_then(|session| session.active_job.take())
        else {
            return;
        };
        self.cut_short(id);
        self.unsubscribe(id);
    }

    /// End a session's automatic index subscription. The last subscriber
    /// cancels the job but keeps its subscription: it is returned so the
    /// caller can wait for the worker to be contained before releasing it.
    pub(super) fn release_auto_index(
        &mut self,
        session: SessionId,
    ) -> Option<JobId> {
        let id = self.session(session)?.auto_index_job.take()?;
        let job = self.job(id)?;
        if !job.terminal && job.subscribers == 1 {
            job.cancel_requested = true;
            return Some(id);
        }
        job.unsubscribe();
        None
    }

    /// Mark a published job for provider repair. One pending job per provider
    /// is enough, because the drain reads the newest generation. Returns true
    /// when the caller has to start the drain.
    pub(super) fn queue_repair(&mut self, id: JobId) -> bool {
        let Some(project) = self.job(id).map(|job| job.spec.clone()) else {
            return false;
        };
        if self
            .jobs
            .iter()
            .any(|job| job.repair_pending && job.spec.project == project.project)
        {
            return false;
        }
        if let Some(job) = self.job(id) {
            job.repair_pending = true;
        }
        !std::mem::replace(&mut self.repair_draining, true)
    }

    pub(super) fn record(&mut self, project: &CStr) -> Option<&mut Record> {
        self.records
            .iter_mut()
            .find(|record| *record.project == *project)
    }

    pub(super) fn record_or_new(&mut self, project: &CStr) -> &mut Record {
        let at = self
            .records
            .iter()
            .position(|record| *record.project == *project)
            .unwrap_or_else(|| {
                self.records.push(Record {
                    project: project.to_owned(),
                    state: "queued",
                    is_async: false,
                    cut_short: false,
                    started_at: String::new(),
                    finished_at: String::new(),
                    error: None,
                });
                self.records.len() - 1
            });
        &mut self.records[at]
    }

    /// Start a fresh attempt record. `cut_short` survives, because it is about
    /// the caller and stays until a later call has carried the advice.
    pub(super) fn begin_record(&mut self, project: &CStr, now: String) {
        let record = self.record_or_new(project);
        record.state = "queued";
        record.is_async = false;
        record.started_at = now;
        record.finished_at.clear();
        record.error = None;
    }

    pub(super) fn finish_record(&mut self, id: JobId, now: String) {
        let Some(job) = self.job(id) else { return };
        let state = match (job.successful, job.cancelled) {
            (true, _) => "succeeded",
            (false, true) => "cancelled",
            (false, false) => "failed",
        };
        let error = job
            .response
            .as_ref()
            .filter(|_| !job.successful)
            .and_then(|response| result_summary(response.to_bytes()));
        let spec = job.spec.clone();
        let record = self.record_or_new(&spec.project);
        record.state = state;
        record.finished_at = now;
        record.error = error;
    }

    /// A synchronous caller stopped waiting for this unfinished job.
    pub(super) fn cut_short(&mut self, id: JobId) {
        let Some(spec) = self
            .job(id)
            .filter(|job| !job.terminal)
            .map(|job| job.spec.clone())
        else {
            return;
        };
        self.record_or_new(&spec.project).cut_short = true;
    }
}

#[cfg(test)]
#[path = "state_test.rs"]
mod tests;
