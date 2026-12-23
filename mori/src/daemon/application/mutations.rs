//! Reservations that keep an index and other writes to a project apart.

use std::ffi::{CStr, c_char, c_void};

use super::native::*;
use super::server::{App, POLL_MS, SessionHandle};
use super::state::SessionId;

/// One wait for the OS lock, between two checks for cancellation.
const LOCK_WAIT_MS: u32 = 100;

impl App {
    /// Reserve a project, or `*` for all of them, and take its OS lock.
    /// Without `wait`, a conflict is refused at once.
    pub(super) fn begin_mutation(
        &self,
        session: Option<SessionId>,
        project: &CStr,
        wait: bool,
    ) -> bool {
        if project.is_empty() {
            return false;
        }
        let id = loop {
            let mut state = self.lock();
            let cancelled = self.stopping()
                || session.is_some_and(|id| state.request_cancelled(id));
            if !cancelled
                && !state.mutation_conflicts(project)
                && !state.job_reserves(project)
            {
                break state.add_mutation(project);
            }
            drop(state);
            if cancelled || !wait {
                return false;
            }
            sleep_ms(POLL_MS);
        };
        if self.project_locks.is_null() {
            return true;
        }
        loop {
            // SAFETY: the lock manager lives as long as the application.
            let acquired = unsafe {
                Lease::acquire(
                    self.project_locks,
                    project,
                    wait.then_some(LOCK_WAIT_MS),
                )
            };
            let mut state = self.lock();
            let cancelled = self.stopping()
                || session.is_some_and(|id| state.request_cancelled(id));
            let failed = match acquired {
                Ok(lease) if !cancelled => {
                    if let Some(mutation) = state
                        .mutations
                        .iter_mut()
                        .find(|mutation| mutation.id == id)
                    {
                        mutation.lease = Some(lease);
                    }
                    return true;
                }
                Ok(lease) => {
                    drop(state);
                    lease.release();
                    state = self.lock();
                    false
                }
                Err(LeaseError::Busy) if wait && !cancelled => continue,
                Err(LeaseError::Busy) => false,
                Err(LeaseError::Failed) => true,
            };
            state.remove_mutation(id);
            drop(state);
            if failed {
                log(
                    Level::Error,
                    c"daemon.project_lock_failed",
                    [(c"project", project), (c"action", c"refuse_mutation")],
                );
            }
            return false;
        }
    }

    pub(super) fn end_mutation(&self, project: &CStr) {
        let mut state = self.lock();
        let Some(mutation) = state
            .mutations
            .iter_mut()
            .find(|mutation| *mutation.project == *project)
            .filter(|mutation| !mutation.releasing)
        else {
            return;
        };
        mutation.releasing = true;
        let id = mutation.id;
        let lease = mutation.lease.take();
        drop(state);
        // The project stays reserved until the OS lock is gone. Otherwise
        // another operation here would see it free and wait for that lock.
        if let Some(lease) = lease {
            lease.release();
        }
        self.lock().remove_mutation(id);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_project_mutation_try_begin(
    app: *const App,
    project: *const c_char,
) -> bool {
    // SAFETY: C lends null or its live application and a live name.
    match unsafe { (app.as_ref(), borrow(project)) } {
        (Some(app), Some(project)) => app.begin_mutation(None, project, false),
        _ => false,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_project_mutation_end(
    app: *const App,
    project: *const c_char,
) {
    // SAFETY: C lends null or its live application and a live name.
    if let (Some(app), Some(project)) =
        unsafe { (app.as_ref(), borrow(project)) }
    {
        app.end_mutation(project);
    }
}

pub(super) unsafe extern "C" fn watcher_begin(
    context: *mut c_void,
    project: *const c_char,
) -> bool {
    // SAFETY: the watcher returns the application it was given.
    unsafe {
        cbm_daemon_application_project_mutation_try_begin(
            context.cast(),
            project,
        )
    }
}

pub(super) unsafe extern "C" fn watcher_end(
    context: *mut c_void,
    project: *const c_char,
) {
    // SAFETY: the watcher returns the application it was given.
    unsafe {
        cbm_daemon_application_project_mutation_end(context.cast(), project);
    }
}

/// The watcher dropped its own entry. Drop the membership of every session,
/// so a later successful index can register the project again.
pub(super) unsafe extern "C" fn watcher_pruned(
    context: *mut c_void,
    project: *const c_char,
) {
    // SAFETY: the watcher returns the application it was given.
    if let (Some(app), Some(project)) =
        unsafe { (context.cast::<App>().as_ref(), borrow(project)) }
    {
        let mut state = app.lock();
        if let Some(id) = state.watch(project).map(|watch| watch.id) {
            state.take_watch(id);
        }
    }
}

/// # Safety
/// `context` is null or a live session handle, `project` null or a string.
unsafe fn session_begin_mutation(
    context: *mut c_void,
    project: *const c_char,
    wait: bool,
) -> bool {
    // SAFETY: the caller vouches for both.
    match unsafe { (context.cast::<SessionHandle>().as_ref(), borrow(project)) }
    {
        (Some(handle), Some(project)) => {
            handle.app().begin_mutation(Some(handle.id), project, wait)
        }
        _ => false,
    }
}

pub(super) unsafe extern "C" fn session_begin(
    context: *mut c_void,
    project: *const c_char,
) -> bool {
    // SAFETY: the MCP server returns the session it was given.
    unsafe { session_begin_mutation(context, project, true) }
}

pub(super) unsafe extern "C" fn session_try_begin(
    context: *mut c_void,
    project: *const c_char,
) -> bool {
    // SAFETY: the MCP server returns the session it was given.
    unsafe { session_begin_mutation(context, project, false) }
}

pub(super) unsafe extern "C" fn session_end(
    context: *mut c_void,
    project: *const c_char,
) {
    // SAFETY: the MCP server returns the session it was given.
    if let (Some(handle), Some(project)) =
        unsafe { (context.cast::<SessionHandle>().as_ref(), borrow(project)) }
    {
        handle.app().end_mutation(project);
    }
}
