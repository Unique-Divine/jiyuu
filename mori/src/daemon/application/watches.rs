//! Which projects the daemon watches, and for whom.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::Ordering;

use super::json::WatchOptions;
use super::native::*;
use super::server::{App, SessionHandle, State};
use super::state::{JobId, SessionId, Watch, WatchId};
use crate::named_watch::{self, Added, Check};

const NAMED_WATCH_LIMIT: usize = 128;

const STRATEGY_GIT: c_int = 1;
const STRATEGY_NONE: c_int = 2;
const STRATEGY_TREE: c_int = 3;

impl App {
    pub(super) fn auto_watch(&self) -> bool {
        // SAFETY: the config lives as long as the application.
        self.config.is_null()
            || unsafe {
                cbm_config_get_bool(self.config, c"auto_watch".as_ptr(), true)
            }
    }

    pub(super) fn remove_watch(&self, state: &mut State, id: WatchId) {
        if let Some(watch) = state.take_watch(id)
            && !self.watcher.is_null()
        {
            // SAFETY: the watcher lives as long as the application.
            unsafe { cbm_watcher_unwatch(self.watcher, lend(&watch.project)) };
        }
    }

    /// Whether watching is switched off. The first to see that ends every
    /// watch.
    pub(super) fn watches_disabled(&self, state: &mut State) -> bool {
        if self.auto_watch() {
            return false;
        }
        while let Some(id) = state.watches.first().map(|watch| watch.id) {
            self.remove_watch(state, id);
        }
        true
    }

    /// End a session's part in its watches. A named watch keeps its own
    /// ownership, and without a named list a permanent daemon keeps the
    /// watches of a session that disconnects.
    pub(super) fn release_watches(
        &self,
        state: &mut State,
        id: SessionId,
        ending: bool,
    ) {
        state.leave_watch_jobs(id, None);
        let keep = ending && state.permanent && !state.named_watch_mode;
        let watches = state
            .session(id)
            .map(|session| std::mem::take(&mut session.watches))
            .unwrap_or_default();
        for watch_id in watches {
            let Some(watch) = state.watch_by_id(watch_id) else {
                continue;
            };
            watch.subscribers = watch.subscribers.saturating_sub(1);
            if !keep && !watch.named && watch.subscribers == 0 {
                self.remove_watch(state, watch_id);
            }
        }
    }

    fn create_watch(
        &self,
        state: &mut State,
        project: &CStr,
        root: &CStr,
        options: WatchOptions,
        named: bool,
    ) -> Option<WatchId> {
        // SAFETY: the watcher lives as long as the application and copies the
        // strings.
        let watched = unsafe {
            if named {
                cbm_watcher_watch_named(self.watcher, lend(project), lend(root))
            } else {
                cbm_watcher_watch(self.watcher, lend(project), lend(root))
            }
        };
        if !watched {
            return None;
        }
        let id = state.next_id();
        state.watches.insert(
            0,
            Watch {
                id,
                project: project.to_owned(),
                root: root.to_owned(),
                options,
                named,
                subscribers: 0,
            },
        );
        Some(id)
    }

    /// Make a session an owner of the project's watch. `args` are those of
    /// the index that led here, if any.
    pub(super) fn register_watch(
        &self,
        state: &mut State,
        id: SessionId,
        project: &CStr,
        root: &CStr,
        args: Option<&CStr>,
    ) {
        if self.watches_disabled(state) || self.watcher.is_null() {
            return;
        }
        let Some(session) = state.session(id) else {
            return;
        };
        let handle = session.handle.get();
        if session.cancelled
            || !session
                .context
                .as_ref()
                .is_some_and(|context| context.owns_background())
            || self.stopping()
            || project.is_empty()
            || root.is_empty()
            || handle.root_allowed(root).is_err()
        {
            return;
        }
        let owned = session.watches.clone();
        let watch = state.watch(project).map(|watch| watch.id);
        if !db_exists(project) {
            if let Some(watch) = watch
                && state.watch_by_id(watch).is_some_and(|watch| !watch.named)
            {
                self.remove_watch(state, watch);
            }
            return;
        }
        let options = args.map(|args| WatchOptions::read(args.to_bytes()));
        let retry = |event| {
            log(
                Level::Warn,
                event,
                [(c"project", project), (c"action", c"retry")],
            );
        };
        let watch_id = if let Some(watch_id) = watch {
            let Some(watch) = state.watch_by_id(watch_id) else {
                return;
            };
            if *watch.root != *root {
                log(
                    Level::Warn,
                    c"daemon.watch.project_collision",
                    [
                        (c"project", project),
                        (c"existing_root", &watch.root),
                        (c"requested_root", root),
                    ],
                );
                return;
            }
            let joined = owned.contains(&watch_id);
            match options {
                Some(Some(options)) => watch.options = options,
                Some(None) if !joined => {
                    retry(c"daemon.watch.late_owner_allocation_failed");
                    return;
                }
                _ => {}
            }
            if joined {
                return;
            }
            state.join_running_watch_job(id, project, root);
            watch_id
        } else {
            let created = options.unwrap_or_else(|| Some(Default::default()));
            let Some(watch_id) = created.and_then(|options| {
                self.create_watch(state, project, root, options, false)
            }) else {
                retry(c"daemon.watch.registration_failed");
                return;
            };
            watch_id
        };
        if let Some(watch) = state.watch_by_id(watch_id) {
            watch.subscribers += 1;
        }
        if let Some(session) = state.session(id) {
            session.watches.insert(0, watch_id);
        }
    }

    /// Bring the watch of a session's own project up to date.
    pub(super) fn refresh_watch(&self, state: &mut State, id: SessionId) {
        if self.watches_disabled(state) {
            return;
        }
        let Some(session) = state.session(id) else {
            return;
        };
        if session.auto_index_job.is_some() || session.request_cancelled() {
            return;
        }
        let handle = session.handle.get();
        if !handle.workspace_allowed(c"watch") {
            self.release_watches(state, id, false);
            return;
        }
        if let (Some(project), Some(root)) = (handle.project(), handle.root()) {
            self.register_watch(state, id, project, root, None);
        }
    }

    /// Have the session watch the project of its index job once it succeeds.
    /// The job can outlive its caller, but only a session that is still
    /// connected then gets the watch.
    pub(super) fn watch_after(
        &self,
        state: &mut State,
        handle: &SessionHandle,
        id: JobId,
        is_async: bool,
    ) {
        if handle.one_shot.load(Ordering::Relaxed)
            || !state.session(handle.id).is_some_and(|session| {
                session.background_eligible && !session.cancelled
            })
            || !self.auto_watch()
        {
            return;
        }
        let Some(job) = state.job(id) else { return };
        if !job.terminal {
            state.want_watch(id, handle.id, is_async);
        } else if job.successful {
            let spec = job.spec.clone();
            self.register_watch(
                state,
                handle.id,
                &spec.project,
                &spec.root,
                Some(&spec.args),
            );
        }
    }

    fn clear_named(&self, state: &mut State, id: WatchId) {
        let Some(watch) = state.watch_by_id(id) else {
            return;
        };
        if watch.subscribers == 0 {
            self.remove_watch(state, id);
        } else {
            watch.named = false;
            // SAFETY: the watcher lives as long as the application.
            unsafe {
                cbm_watcher_set_named(self.watcher, lend(&watch.project), false)
            };
        }
    }
}

/// How the watcher sees a project, for `index_status`. The watcher's lock and
/// the application's are taken one after the other, never nested.
pub(super) unsafe extern "C" fn status(
    context: *mut c_void,
    project: *const c_char,
    out: *mut WatchStatus,
) {
    // SAFETY: the MCP server returns the session it was given, and lends the
    // name and an initialized status.
    let (handle, name, out) = unsafe {
        (
            context.cast::<SessionHandle>().as_ref(),
            borrow(project),
            &mut *out,
        )
    };
    let Some(handle) = handle.filter(|handle| !handle.app().watcher.is_null())
    else {
        out.reason = c"watcher_disabled".as_ptr();
        return;
    };
    let app = handle.app();
    let mut info = WatchInfo::default();
    // SAFETY: the watcher lives as long as the application.
    if unsafe { cbm_watcher_project_info(app.watcher, project, &mut info) } {
        out.watched = true;
        out.strategy = match info.strategy {
            STRATEGY_GIT => c"git",
            STRATEGY_TREE => c"tree",
            STRATEGY_NONE => c"none",
            _ => c"pending",
        }
        .as_ptr();
        out.poll_interval_ms = info.poll_interval_ms;
        out.last_scan_unix_s = info.last_scan_unix_s;
        out.index_failures = info.index_failures;
        return;
    }
    let reason = if name.is_none() || handle.project() != name {
        c"not_session_project"
    } else if !app.auto_watch() {
        c"auto_watch_off"
    } else if app
        .lock()
        .session(handle.id)
        .is_some_and(|session| session.background_eligible)
    {
        c"not_registered"
    } else {
        // Only MCP sessions run the background initialization.
        c"cli_session"
    };
    out.reason = reason.as_ptr();
}

/// `cbm_daemon_named_watch_t`.
#[repr(C)]
pub(super) struct NamedWatch {
    pub(super) project: *const c_char,
    pub(super) root: *const c_char,
    pub(super) pending: bool,
}

/// One application of a full named-watch snapshot.
struct Snapshot<'a> {
    app: &'a App,
    state: &'a mut State,
    entries: &'a mut [NamedWatch],
    /// Set when an accepted entry still waits for its checkout.
    waiting: bool,
}

impl Snapshot<'_> {
    fn entry(&self, index: usize) -> (Option<&CStr>, Option<&CStr>) {
        let entry = &self.entries[index];
        // SAFETY: C lends null or live strings for the call.
        unsafe { (borrow(entry.project), borrow(entry.root)) }
    }

    /// Whether the entry names one project and one root that agree with what
    /// the daemon already knows. Also whether the root exists.
    fn validate(&mut self, index: usize) -> (bool, bool) {
        let (Some(project), Some(root)) = self.entry(index) else {
            return (false, false);
        };
        // SAFETY: the path is live.
        if project.is_empty()
            || !unsafe { cbm_hook_path_is_abs(lend(root)) }
            || !is_sanitized_project(project)
        {
            return (false, false);
        }
        let kind = path_kind(root);
        let present = kind != Kind::Absent;
        if present {
            let allowed = std::env::var_os("CBM_ALLOWED_ROOT").map(|value| {
                c_string(std::os::unix::ffi::OsStringExt::into_vec(value))
            });
            if kind != Kind::Directory
                || canonical_path(root).as_deref() != Some(root)
                || root_allowed(root, lend_optional(allowed.as_deref())).is_err()
            {
                return (false, present);
            }
        }
        if (0..index).any(|other| {
            let (other_project, other_root) = self.entry(other);
            other_project == Some(project) || other_root == Some(root)
        }) {
            return (false, present);
        }
        let (project, root) = (project.to_owned(), root.to_owned());
        let known_root: Option<CString> =
            match self.state.watch(&project).map(|watch| watch.root.clone()) {
                Some(watched) => Some(watched),
                None => self
                    .state
                    .active_job(&project)
                    .map(|job| job.spec.root.clone()),
            };
        let agrees = match known_root {
            Some(known) => known == root,
            None => database_agrees(&project, &root),
        };
        (agrees, present)
    }
}

/// Whether the project has no database yet, or one built from this root.
fn database_agrees(project: &CStr, root: &CStr) -> bool {
    let Some(path) = db_path(project) else {
        return false;
    };
    match path_kind(&path) {
        Kind::Absent => true,
        Kind::File => stored_root_matches(&path, project, root),
        _ => false,
    }
}

impl named_watch::Registry for Snapshot<'_> {
    type Watch = WatchId;

    fn check(&mut self, index: usize) -> Check {
        let (valid, present) = self.validate(index);
        Check {
            valid,
            present,
            was_pending: self.entries[index].pending,
        }
    }

    fn add(&mut self, index: usize, present: bool) -> Option<Added<WatchId>> {
        let (Some(project), Some(root)) = self.entry(index) else {
            return None;
        };
        let (project, root) = (project.to_owned(), root.to_owned());
        let Some(watch) = self.state.watch(&project) else {
            if !present {
                return Some(Added::Deferred);
            }
            return self
                .app
                .create_watch(
                    self.state,
                    &project,
                    &root,
                    WatchOptions::default(),
                    true,
                )
                .map(Added::New);
        };
        if watch.named {
            return Some(Added::Kept);
        }
        // SAFETY: the watcher lives as long as the application.
        if !unsafe {
            cbm_watcher_set_named(self.app.watcher, lend(&project), true)
        } {
            return None;
        }
        watch.named = true;
        Some(Added::New(watch.id))
    }

    fn undo(&mut self, watch: WatchId) {
        self.app.clear_named(self.state, watch);
    }

    fn commit(&mut self, deferred: &[bool]) {
        let watches: Vec<_> = self
            .state
            .watches
            .iter()
            .filter(|watch| {
                !(0..deferred.len()).any(|index| {
                    !deferred[index]
                        && self.entry(index).0 == Some(&*watch.project)
                })
            })
            .map(|watch| watch.id)
            .collect();
        for watch in watches {
            self.app.clear_named(self.state, watch);
        }
        for (entry, &deferred) in self.entries.iter_mut().zip(deferred) {
            entry.pending = deferred;
            self.waiting |= deferred;
        }
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_application_reconcile_named_watches(
    app: *const App,
    entries: *mut NamedWatch,
    count: usize,
    pending: *mut bool,
) -> bool {
    // SAFETY: C lends null or its live application, `count` entries and an
    // optional output for the call.
    let (app, pending, entries) = unsafe {
        let pending = pending.as_mut();
        let entries = if count == 0 {
            &mut []
        } else if entries.is_null() || count > NAMED_WATCH_LIMIT {
            if let Some(pending) = pending {
                *pending = false;
            }
            return false;
        } else {
            std::slice::from_raw_parts_mut(entries, count)
        };
        (app.as_ref(), pending, entries)
    };
    let mut waiting = false;
    let accepted = app.is_some_and(|app| {
        let mut state = app.lock();
        if !state.permanent || app.stopping() {
            return false;
        }
        state.named_watch_mode = true;
        if app.watcher.is_null() || app.watches_disabled(&mut state) {
            return count == 0;
        }
        log(
            Level::Debug,
            c"daemon.named_watch.reconcile",
            [(c"implementation", c"rust")],
        );
        let mut snapshot = Snapshot {
            app,
            state: &mut state,
            entries,
            waiting: false,
        };
        let accepted = named_watch::reconcile(&mut snapshot, count);
        waiting = snapshot.waiting;
        accepted
    });
    if let Some(pending) = pending {
        *pending = waiting;
    }
    accepted
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_daemon_application_named_watches_match(
    app: *const App,
    entries: *const NamedWatch,
    count: usize,
) -> bool {
    // SAFETY: C lends null or its live application and `count` entries.
    let (app, entries) = unsafe {
        let entries = if count == 0 {
            &[]
        } else if entries.is_null() {
            return false;
        } else {
            std::slice::from_raw_parts(entries, count)
        };
        (app.as_ref(), entries)
    };
    let Some(app) = app else { return false };
    let mut state = app.lock();
    entries.iter().filter(|entry| !entry.pending).all(|entry| {
        // SAFETY: C lends null or live strings for the call.
        let (project, root) =
            unsafe { (borrow(entry.project), borrow(entry.root)) };
        project
            .and_then(|project| state.watch(project))
            .is_some_and(|watch| watch.named && Some(&*watch.root) == root)
    })
}
