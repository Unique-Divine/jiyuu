//! `index_repository` for a session, and the index operations the watcher and
//! the UI start.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicI32, Ordering};

use super::jobs::{Refusal, async_hint};
use super::json::{JobArgs, Object};
use super::native::*;
use super::server::{App, POLL_MS, SessionHandle, State};
use super::state::JobId;

const INDEX_FAILED: c_int = -1;
const INDEX_DONE: c_int = 0;
const INDEX_SKIPPED: c_int = 1;

const UNKNOWN_MESSAGE_MAX: usize = PATH_CAP - 1;

const CUT_SHORT_NOTICE: &str = concat!(
    "The previous synchronous index_repository call for this project was cut \
     short before the index finished (client cancel, call deadline or \
     disconnect). ",
    async_hint!()
);
const CANCELLED: &str = concat!(
    "index operation cancelled for this session. ",
    async_hint!()
);

static BUSY_QUEUE_WAITS: AtomicI32 = AtomicI32::new(0);

/// How often a synchronous index waited for a job slot. A test waits for this
/// to change to know that a request is queued.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_application_busy_queue_waits_for_test() -> c_int {
    BUSY_QUEUE_WAITS.load(Ordering::Acquire)
}

fn refuse(message: &str) -> Option<CText> {
    tool_result(&c_string(message), true)
}

fn refusal_text(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::OptionsConflict => {
            "another index operation for this project is active with \
             different options"
        }
        _ => "daemon index coordinator is stopping or unavailable",
    }
}

/// Wait for the whole index. The request queues behind the job limit, and its
/// cancellation drops only its own subscription.
fn run_sync(handle: &SessionHandle, root: &CStr, args: &CStr) -> Option<CText> {
    let app = handle.app();
    let Some(project) = project_key(Some(root), args) else {
        return refuse("failed to derive index project identity");
    };
    // Taken before the wait. If this call is cut short too, its own
    // cancellation sets the mark again, so the advice is never lost in a
    // reply that nobody reads.
    let notice = app
        .lock()
        .record(&project)
        .is_some_and(|record| std::mem::take(&mut record.cut_short));
    let response = wait_for_index(handle, &project, root, args);
    if !notice {
        return response;
    }
    // SAFETY: C takes over the response and returns an owned one.
    unsafe {
        CText::new(cbm_mcp_tool_result_add_notice(
            into_raw(response),
            lend(&c_string(CUT_SHORT_NOTICE)),
        ))
    }
}

fn wait_for_index(
    handle: &SessionHandle,
    project: &CStr,
    root: &CStr,
    args: &CStr,
) -> Option<CText> {
    let app = handle.app();
    let id = loop {
        app.reap_jobs();
        let refusal = match app.subscribe(&mut app.lock(), project, root, args) {
            Ok(id) => break id,
            Err(refusal) => refusal,
        };
        if !matches!(refusal, Refusal::Busy | Refusal::Cancelling) {
            return refuse(refusal_text(refusal));
        }
        BUSY_QUEUE_WAITS.fetch_add(1, Ordering::Release);
        let mut state = app.lock();
        if state.request_cancelled(handle.id) {
            state.record_or_new(project).cut_short = true;
            return refuse(CANCELLED);
        }
        drop(state);
        sleep_ms(POLL_MS);
    };
    let mut state = app.lock();
    if state.request_cancelled(handle.id) {
        state.cut_short(id);
        state.unsubscribe(id);
        return refuse(CANCELLED);
    }
    match state.session(handle.id) {
        Some(session) if session.active_job.is_none() => {
            session.active_job = Some(id);
        }
        _ => {
            state.unsubscribe(id);
            return refuse("this session already has an active index operation");
        }
    }
    app.watch_after(&mut state, handle, id, false);
    drop(state);
    loop {
        let mut state = app.lock();
        let Some(session) = state
            .session(handle.id)
            .filter(|session| session.active_job == Some(id))
        else {
            // The cancellation took the subscription.
            return refuse(CANCELLED);
        };
        // Cleared only when the job is terminal.
        session.active_job = None;
        let response = match state.job(id) {
            Some(job) if !job.terminal => None,
            job => Some(job.and_then(|job| job.response.clone())),
        };
        if let Some(response) = response {
            state.unsubscribe(id);
            drop(state);
            let response =
                response.and_then(|text| CText::copy(text.as_c_str()));
            app.reap_jobs();
            return response
                .or_else(|| refuse("index coordinator lost its result"));
        }
        if let Some(session) = state.session(handle.id) {
            session.active_job = Some(id);
        }
        drop(state);
        sleep_ms(POLL_MS);
    }
}

/// Start or join the project's job and return at once. The application holds
/// one subscription until the job ends, so neither this request, nor its
/// cancellation, nor the end of its session cancels the job. It never queues
/// behind the job limit.
fn start_async(
    handle: &SessionHandle,
    root: &CStr,
    args: &CStr,
) -> Option<CText> {
    let app = handle.app();
    {
        // A temporary daemon stops with its last session, and a one-shot
        // session ends right after the reply. An MCP session that stays
        // connected is a valid host even when it is the only one.
        let state = app.lock();
        if !state.permanent
            && handle.one_shot.load(Ordering::Relaxed)
            && !state.other_live_session(handle.id)
        {
            return refuse(
                "async indexing needs a daemon that outlives this command: \
                 this one-shot call is the only client of a temporary daemon, \
                 which stops (cancelling the job) when the command exits. Run \
                 `mori daemon start` (or keep an MCP session open), then \
                 retry; or call without async",
            );
        }
    }
    let Some(project) = project_key(Some(root), args) else {
        return refuse("failed to derive index project identity");
    };
    app.reap_jobs();
    let started = {
        // The job cannot publish between the subscription and the claim, so
        // its publication always releases this subscription.
        let mut state = app.lock();
        app.subscribe(&mut state, &project, root, args)
            .map(|id| claim_async(app, handle, &mut state, id, &project))
    };
    let (job_state, joined) = match started {
        Ok(started) => started,
        Err(Refusal::Busy) => {
            return refuse(
                "daemon index job limit reached; async requests do not \
                 queue. Retry async later, or call without async to wait for \
                 a slot",
            );
        }
        Err(Refusal::Cancelling) => {
            return refuse(
                "the previous index of this project is still being \
                 cancelled; retry async shortly",
            );
        }
        Err(refusal) => return refuse(refusal_text(refusal)),
    };
    log(
        Level::Info,
        c"daemon.index.async",
        [
            (c"project", &project),
            (c"joined", if joined { c"true" } else { c"false" }),
        ],
    );
    let mut reply = Object::new();
    reply.string("project", &project.to_string_lossy());
    reply.string("state", job_state);
    reply.boolean("async", true);
    reply.boolean("joined", joined);
    reply.string(
        "poll",
        "call index_repository with the same repo_path and status: true \
         until state is succeeded, failed or cancelled",
    );
    tool_result(&c_string(reply.end()), false)
}

/// Turn the caller's subscription into the job's one async subscription.
fn claim_async(
    app: &App,
    handle: &SessionHandle,
    state: &mut State,
    id: JobId,
    project: &CStr,
) -> (&'static str, bool) {
    app.watch_after(state, handle, id, true);
    let mut started = ("queued", false);
    if let Some(job) = state.job(id) {
        started.1 = job.async_owned || job.subscribers > 1;
        if job.async_owned {
            job.unsubscribe();
        }
        job.async_owned = true;
        if job.worker_started {
            started.0 = "running";
        }
    }
    let record = state.record_or_new(project);
    record.is_async = true;
    // The caller took the advice.
    record.cut_short = false;
    started
}

pub(super) unsafe extern "C" fn execute(
    context: *mut c_void,
    root: *const c_char,
    args: *const c_char,
    is_async: bool,
) -> *mut c_char {
    // SAFETY: the MCP server returns the session it was given and lends the
    // strings.
    let (handle, root, args) = unsafe {
        (
            context.cast::<SessionHandle>().as_ref(),
            borrow(root),
            borrow(args),
        )
    };
    let (Some(handle), Some(root), Some(args)) = (handle, root, args) else {
        return std::ptr::null_mut();
    };
    into_raw(if is_async {
        start_async(handle, root, args)
    } else {
        run_sync(handle, root, args)
    })
}

/// The project of the named watch on this root, if there is one.
pub(super) unsafe extern "C" fn named_owner(
    context: *mut c_void,
    root: *const c_char,
    owner: *mut *mut c_char,
) -> bool {
    // SAFETY: the MCP server returns the session it was given, lends the root
    // and takes over the owner's name.
    unsafe {
        let handle = &*context.cast::<SessionHandle>();
        let root = borrow(root);
        let state = handle.app().lock();
        let Some(watch) = state
            .watches
            .iter()
            .find(|watch| watch.named && Some(&*watch.root) == root)
        else {
            return true;
        };
        *owner = into_raw(CText::copy(&watch.project));
        !(*owner).is_null()
    }
}

/// `index_repository(status: true)`: the live job, or the last known outcome.
/// A project indexed before this daemon started is idle.
pub(super) unsafe extern "C" fn status(
    context: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    // SAFETY: the MCP server returns the session it was given and lends the
    // name.
    let (handle, project) =
        unsafe { (context.cast::<SessionHandle>().as_ref(), borrow(project)) };
    let (Some(handle), Some(project)) = (handle, project) else {
        return std::ptr::null_mut();
    };
    into_raw(match index_status(handle.app(), project) {
        Some(reply) => tool_result(&reply, false),
        None => {
            let mut message = [
                b"no index job or index is known for project '",
                project.to_bytes(),
                b"'; start one with index_repository(repo_path=..., async: \
                  true)",
            ]
            .concat();
            message.truncate(UNKNOWN_MESSAGE_MAX);
            tool_result(&c_string(message), true)
        }
    })
}

fn index_status(app: &App, project: &CStr) -> Option<CString> {
    let has_db = db_exists(project);
    let mut reply = Object::new();
    reply.string("project", &project.to_string_lossy());
    let mut state = app.lock();
    let job = state
        .active_job(project)
        .map(|job| (job.cancel_requested, job.worker_started));
    let record = state.record(project);
    match (job, &record) {
        (Some((true, _)), _) => reply.string("state", "cancelling"),
        (Some((false, true)), _) => reply.string("state", "running"),
        (Some((false, false)), _) => reply.string("state", "queued"),
        (None, Some(record)) => reply.string("state", record.state),
        (None, None) if has_db => {
            reply.string("state", "idle");
            reply.string(
                "detail",
                "no index job has run for this project in this daemon \
                 generation; index_status describes the published graph",
            );
        }
        (None, None) => return None,
    }
    if let Some(record) = record {
        reply.boolean("async", record.is_async);
        if !record.started_at.is_empty() {
            reply.string("started_at", &record.started_at);
        }
        if !record.finished_at.is_empty() {
            reply.string("finished_at", &record.finished_at);
        }
        if let Some(error) = &record.error {
            reply.string("error", error);
        }
        if record.cut_short {
            reply.string("notice", CUT_SHORT_NOTICE);
        }
    }
    if matches!(job, Some((false, _))) {
        reply.string(
            "poll",
            "call again with status: true until state is succeeded, failed \
             or cancelled",
        );
    }
    Some(c_string(reply.end()))
}

/// A job that the watcher or the UI waits for.
struct Admitted {
    id: JobId,
    /// The watcher keeps its own subscription until the job ends.
    owned: bool,
}

impl App {
    /// Index a project in the background and wait for the result. With
    /// `watched`, only while a live watch asks for it.
    fn background_index(
        &self,
        project: &CStr,
        root: &CStr,
        watched: bool,
    ) -> c_int {
        let prepared = canonical_directory(root).and_then(|root| {
            let settings = index_settings(self.config)?;
            let name = is_custom_project(project, &root)
                .then(|| project.to_str().map(str::to_owned))
                .transpose()
                .ok()?;
            let args = JobArgs {
                repo_path: root.to_str().ok()?.to_owned(),
                doc_candidates: settings.doc_candidates,
                policy: settings.policy,
                name,
                watch: None,
            };
            let key = project_key(Some(&root), &c_string(args.write()))?;
            Some((root, args, key))
        });
        let Some((root, args, key)) = prepared else {
            return INDEX_FAILED;
        };
        self.reap_jobs();
        let admitted = if watched {
            self.admit_watched(project, &key, &root, args)
                .ok_or(INDEX_SKIPPED)
        } else {
            let args = c_string(args.write());
            self.subscribe(&mut self.lock(), &key, &root, &args)
                .map(|id| Admitted { id, owned: true })
                .map_err(|refusal| match refusal {
                    Refusal::Unavailable => INDEX_FAILED,
                    _ => INDEX_SKIPPED,
                })
        };
        match admitted {
            Ok(job) => self.wait_for_job(job, watched),
            Err(result) => result,
        }
    }

    /// Admit the job of a watcher callback. The sessions that own the watch
    /// own the job, so the job ends with the last of them. A permanent daemon
    /// or a named watch owns it too, and the callback itself only waits.
    fn admit_watched(
        &self,
        project: &CStr,
        key: &CStr,
        root: &CStr,
        mut args: JobArgs,
    ) -> Option<Admitted> {
        let mut state = self.lock();
        self.watches_disabled(&mut state);
        let unowned = state.permanent
            && state.active_job(key).is_none()
            && state
                .watch(project)
                .is_some_and(|watch| !watch.named && watch.subscribers == 0);
        let watch = state.watch(project)?;
        let watch_id = watch.id;
        if unowned && !db_exists(project) {
            // Another session or the CLI deleted the project. Indexing it
            // would bring it back. A running job also removes the database
            // while it rebuilds it, so a missing one means nothing then.
            self.remove_watch(&mut state, watch_id);
            return None;
        }
        let same_root = *watch.root == *root;
        let same_project = *watch.project == *key;
        let named = watch.named;
        let subscribed = watch.subscribers > 0;
        args.watch = Some(watch.options.clone());
        let owned = named || (state.permanent && !state.named_watch_mode);
        if !same_root || !(subscribed || owned) {
            return None;
        }
        let args = c_string(args.write());
        let id = self.subscribe(&mut state, key, root, &args).ok()?;
        let owners = if same_project {
            state.join_watch_owners(watch_id, id)
        } else {
            0
        };
        if !owned {
            state.unsubscribe(id);
            if owners == 0 {
                return None;
            }
        }
        state.job(id)?.watcher_waiters += 1;
        Some(Admitted { id, owned })
    }

    fn wait_for_job(&self, admitted: Admitted, watched: bool) -> c_int {
        let Admitted { id, owned } = admitted;
        let result = loop {
            let mut state = self.lock();
            let result = match state.job(id) {
                Some(job) if !job.terminal => None,
                Some(job) if job.successful => Some(INDEX_DONE),
                Some(job) if job.cancelled => Some(INDEX_SKIPPED),
                _ => Some(INDEX_FAILED),
            };
            if let Some(result) = result {
                if watched {
                    state.end_watch_job(id);
                    if let Some(job) = state.job(id) {
                        job.watcher_waiters =
                            job.watcher_waiters.saturating_sub(1);
                    }
                }
                if owned {
                    state.unsubscribe(id);
                }
                break result;
            }
            drop(state);
            sleep_ms(POLL_MS);
        };
        self.reap_jobs();
        result
    }
}

/// # Safety
/// `app` is null or live, and the strings are null or live.
unsafe fn background_index(
    app: *const App,
    project: *const c_char,
    root: *const c_char,
    watched: bool,
) -> c_int {
    // SAFETY: the caller vouches for all of them.
    match unsafe { (app.as_ref(), borrow(project), borrow(root)) } {
        (Some(app), Some(project), Some(root)) => {
            app.background_index(project, root, watched)
        }
        _ => INDEX_FAILED,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_index(
    app: *const App,
    project: *const c_char,
    root: *const c_char,
) -> c_int {
    // SAFETY: C lends its live application and strings.
    unsafe { background_index(app, project, root, false) }
}

/// The watcher's callback. Zero is success, a positive value asks for a retry
/// and a negative one is a failure.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_watcher_index(
    project: *const c_char,
    root: *const c_char,
    context: *mut c_void,
) -> c_int {
    // SAFETY: the watcher returns the application it was given.
    unsafe { background_index(context.cast(), project, root, true) }
}
