//! Cross-repository links after a project gets a new graph: the drain that
//! follows a publication, and the thread that recovers what was left.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use super::json::Value;
use super::native::*;
use super::server::App;
use crate::job_recovery::provider_repair::{self, Saved};
use crate::repair_recovery::{self, Decision};

const LEASE_RETRY_MS: u64 = 200;
const RECOVERY_RETRY_MS: u32 = 2000;
/// Projects recovered under one lease.
const RECOVERY_BATCH: usize = 8;
const ALL_PROJECTS: &CStr = c"*";

fn log_deferred(provider: &CStr, reason: &CStr) {
    log(
        Level::Info,
        c"cross_repo.repair_deferred",
        [(c"provider", provider), (c"reason", reason)],
    );
}

fn count_text(count: impl ToString) -> CString {
    c_string(count.to_string())
}

/// The generation of a graph that was just published, if it has one, and
/// whether links from other projects still wait for it. `None` when the graph
/// cannot be read now, which keeps that mark for the recovery.
fn read_publication(project: &CStr) -> Option<(Option<CString>, bool)> {
    let snapshot = Snapshot::open(&db_path(project)?).ok()?;
    let read = snapshot
        .reverse_pending(project)
        .map(|pending| (snapshot.generation(), pending));
    let consistent = snapshot.close();
    read.filter(|_| consistent)
}

struct RepairBatch<'a> {
    app: &'a App,
    provider: &'a CStr,
    attempted: &'a mut HashSet<CString>,
    retry: bool,
}

unsafe extern "C" fn repair_client(
    context: *mut c_void,
    client: *const c_char,
    _: *const *const c_char,
    target_count: c_int,
) {
    // SAFETY: the scan returns the batch it was given and lends the name.
    let (batch, client) =
        unsafe { (&mut *context.cast::<RepairBatch>(), borrow(client)) };
    let Some(client) = client else { return };
    // The saved selection covers every provider, so once is enough.
    if batch.attempted.insert(client.to_owned())
        && !batch
            .app
            .repair_client(batch.provider, client, target_count)
    {
        batch.retry = true;
    }
}

unsafe extern "C" fn report_client(
    provider: *mut c_void,
    client: *const c_char,
    _: *const *const c_char,
    target_count: c_int,
) {
    // SAFETY: the scan returns the provider it was given and lends the name.
    if let (Some(provider), Some(client)) =
        unsafe { (borrow(provider.cast()), borrow(client)) }
    {
        log(
            Level::Info,
            c"cross_repo.repair_candidate",
            [
                (c"provider", provider),
                (c"client", client),
                (c"targets", &count_text(target_count)),
            ],
        );
    }
}

impl App {
    /// Link a client again from its saved selection. The caller holds the
    /// wildcard reservation. This never indexes or publishes a source.
    fn repair_client(
        &self,
        provider: &CStr,
        client: &CStr,
        target_count: c_int,
    ) -> bool {
        // SAFETY: the name and the flag outlive the call.
        let complete = unsafe {
            cbm_cross_repo_repair_saved(lend(client), self.stopping_flag())
        };
        let status = if complete { c"repaired" } else { c"pending" };
        log(
            Level::Info,
            c"cross_repo.repair_result",
            [
                (c"provider", provider),
                (c"client", client),
                (c"targets", &count_text(target_count)),
                (c"status", status),
            ],
        );
        complete
    }

    /// Update the links from other projects to this one. The caller holds the
    /// wildcard reservation. A failure keeps the publication's pending mark.
    fn reconcile_reverse(&self, project: &CStr) -> bool {
        // SAFETY: the name and the flag outlive the call.
        let complete = unsafe {
            cbm_cross_repo_reconcile_published(
                lend(project),
                self.stopping_flag(),
            )
        };
        if !complete {
            log(
                Level::Info,
                c"cross_repo.reverse_pending",
                [(c"project", project)],
            );
        }
        complete
    }

    /// Reserve every project, however long that takes. False when the daemon
    /// stops first.
    fn wait_for_all_projects(&self, provider: Option<&CStr>) -> bool {
        if self.begin_mutation(None, ALL_PROJECTS, false) {
            return true;
        }
        if let Some(provider) = provider.filter(|_| !self.stopping()) {
            log_deferred(provider, c"lease");
        }
        while !self.stopping() {
            sleep_ms(LEASE_RETRY_MS);
            if self.begin_mutation(None, ALL_PROJECTS, false) {
                return true;
            }
        }
        false
    }

    /// Run the pending repairs of all published jobs. The caller has already
    /// published its own reply.
    pub(super) fn drain_repairs(&self, provider: &CStr) {
        let reserved = self.wait_for_all_projects(Some(provider));
        let mut attempted = HashSet::new();
        let mut retry = false;
        loop {
            let mut state = self.lock();
            let Some((id, spec)) = state
                .jobs
                .iter()
                .find(|job| job.repair_pending)
                .map(|job| (job.id, job.spec.clone()))
            else {
                state.repair_draining = false;
                break;
            };
            drop(state);
            let publication = (reserved && !self.stopping())
                .then(|| read_publication(&spec.project))
                .flatten();
            if let Some((Some(generation), pending)) = publication {
                if pending {
                    retry |= !self.reconcile_reverse(&spec.project);
                }
                retry |= !self.repair_clients(
                    &spec.project,
                    &generation,
                    &mut attempted,
                );
            } else if !self.stopping() {
                log_deferred(&spec.project, c"own_snapshot");
                retry = true;
            }
            if let Some(job) = self.lock().job(id) {
                job.repair_pending = false;
            }
        }
        if reserved {
            self.end_mutation(ALL_PROJECTS);
        }
        if retry {
            self.request_recovery();
        }
    }

    /// Repair the clients that linked an older graph of this provider. False
    /// when some of them need another try.
    fn repair_clients(
        &self,
        provider: &CStr,
        generation: &CStr,
        attempted: &mut HashSet<CString>,
    ) -> bool {
        let mut batch = RepairBatch {
            app: self,
            provider,
            attempted,
            retry: false,
        };
        // SAFETY: the scan uses the batch, the strings and the flag only
        // during the call.
        let complete = unsafe {
            cbm_cross_repo_visit_stale_clients(
                lend(provider),
                lend(generation),
                repair_client,
                ptr::from_mut(&mut batch).cast(),
                self.stopping_flag(),
            )
        };
        if complete {
            log(
                Level::Info,
                c"cross_repo.repair_scan_complete",
                [(c"provider", provider)],
            );
        } else if !self.stopping() {
            log_deferred(provider, c"client_scan");
        }
        complete && !batch.retry
    }

    /// Finish the links to a project whose graph did not change. Returns true
    /// when the recovery has to try again. `repair` is whether that recovery
    /// is on.
    pub(super) fn reconcile_after(&self, project: &CStr, repair: bool) -> bool {
        let Some((_, pending)) = read_publication(project) else {
            if repair {
                log_deferred(project, c"own_snapshot");
            }
            return repair;
        };
        if !pending {
            return false;
        }
        let mut reconciled = false;
        if self.begin_mutation(None, ALL_PROJECTS, false) {
            reconciled = self.reconcile_reverse(project);
            self.end_mutation(ALL_PROJECTS);
        }
        repair && !reconciled
    }

    /// Log the clients a repair would touch, and change nothing.
    pub(super) fn report_stale_clients(
        &self,
        provider: &CStr,
        generation: &CStr,
    ) {
        // SAFETY: the scan uses the strings and the flag only during the
        // call, and the callback only reads the provider.
        let complete = unsafe {
            cbm_cross_repo_visit_stale_clients(
                lend(provider),
                lend(generation),
                report_client,
                lend(provider).cast_mut().cast(),
                self.stopping_flag(),
            )
        };
        let event = if complete {
            c"cross_repo.repair_scan_complete"
        } else {
            c"cross_repo.repair_scan_incomplete"
        };
        log(Level::Info, event, [(c"provider", provider)]);
    }

    /// Start the recovery thread, or have the running one scan again.
    pub(super) fn request_recovery(&self) {
        let mut state = self.lock();
        if !self.repair_enabled || !state.permanent || self.stopping() {
            return;
        }
        if state.recovery.thread.is_some() && !state.recovery.done {
            state.recovery.requested = true;
            return;
        }
        if let Some(thread) = state.recovery.thread.take() {
            // It marked itself done as its last use of the application.
            thread.join();
        }
        state.recovery.done = false;
        // SAFETY: the application joins the thread before it is freed.
        state.recovery.thread = unsafe {
            Thread::start(recovery_thread, ptr::from_ref(self).cast_mut().cast())
        };
        if state.recovery.thread.is_none() {
            log(
                Level::Warn,
                c"cross_repo.repair_deferred",
                [(c"reason", c"recovery_thread_start")],
            );
        }
    }

    /// Recover one project's links from what it saved. The caller holds the
    /// wildcard reservation. False when it needs another try.
    fn recover_project(&self, project: &CStr) -> bool {
        if cache_dir().is_none() {
            return false;
        }
        let Some(path) = db_path(project) else {
            return true;
        };
        if matches!(
            path_kind(&path),
            Kind::Absent | Kind::Directory | Kind::Other
        ) {
            return true;
        }
        let saved = match read_saved(&path, project) {
            Ok(saved) => saved,
            Err(SnapshotError::NoGraph) => return true,
            Err(SnapshotError::Unreadable) => return false,
        };
        let decision = provider_repair::decide(
            &project.to_string_lossy(),
            &saved,
            |name| CString::new(name).is_ok_and(|name| is_valid_project(&name)),
            |name| read_generation(&c_string(name))?.into_string().ok(),
        );
        match decision {
            provider_repair::Decision::Pending => false,
            provider_repair::Decision::Settled => true,
            provider_repair::Decision::Repair => self.repair_client(
                c"recovery",
                project,
                saved.targets.len() as c_int,
            ),
            provider_repair::Decision::Reconcile => {
                self.reconcile_reverse(project)
            }
            provider_repair::Decision::WildcardBlocked(reason) => {
                log(
                    Level::Info,
                    c"cross_repo.recovery_skipped",
                    [(c"project", project), (c"reason", reason)],
                );
                true
            }
        }
    }
}

/// Read a project's saved selection and observations, and close the graph
/// again before any repair writes.
fn read_saved(path: &CStr, project: &CStr) -> Result<Saved, SnapshotError> {
    let snapshot = Snapshot::open(path)?;
    let saved = read_selection(&snapshot, project);
    let consistent = snapshot.close();
    saved
        .filter(|_| consistent)
        .ok_or(SnapshotError::Unreadable)
}

fn read_selection(snapshot: &Snapshot, project: &CStr) -> Option<Saved> {
    let meta = |prefix: &str| {
        let key = [prefix.as_bytes(), b":", project.to_bytes()].concat();
        snapshot.meta(&c_string(key)).ok()
    };
    let strings = |targets: Value| {
        let items = targets.items().unwrap_or_default();
        items.into_iter().map(Value::string).collect()
    };
    let targets: Vec<_> = match meta("cross_repo_targets")? {
        Some(selection) => strings(Value::read(&selection)?),
        None => match meta("cross_repo_last_run")? {
            Some(run) => {
                let run = Value::read(&run)?;
                run.get("outcome")
                    .and_then(Value::string)
                    .filter(|outcome| outcome == "complete")
                    .and_then(|_| run.get("targets"))
                    .map(strings)
                    .unwrap_or_default()
            }
            None => Vec::new(),
        },
    };
    let mut observed = Vec::new();
    if !targets.is_empty()
        && let Some(peers) = meta("cross_repo_peers")?
    {
        let peers = Value::read(&peers)?.members().unwrap_or_default();
        observed.extend(
            peers
                .into_iter()
                .map(|(name, generation)| (name, generation.string())),
        );
    }
    Some(Saved {
        targets,
        observed,
        reverse_pending: snapshot.reverse_pending(project)?,
    })
}

/// One life of the recovery thread.
struct Recovery<'a> {
    app: &'a App,
    /// The projects that still need work. `None` until a scan succeeds.
    projects: Option<Vec<CString>>,
}

impl repair_recovery::Recovery for Recovery<'_> {
    fn stopping(&self) -> bool {
        self.app.stopping()
    }

    fn run_batch(&mut self, full_scan: bool) -> bool {
        let app = self.app;
        if full_scan {
            self.projects = indexed_projects(|| app.stopping());
        }
        let Some(projects) = &mut self.projects else {
            return false;
        };
        let mut next = 0;
        while next < projects.len() && app.wait_for_all_projects(None) {
            for _ in 0..RECOVERY_BATCH {
                if app.stopping() || next == projects.len() {
                    break;
                }
                if app.recover_project(&projects[next]) {
                    projects.remove(next);
                } else {
                    next += 1;
                }
            }
            app.end_mutation(ALL_PROJECTS);
        }
        if full_scan && !app.stopping() {
            log(
                Level::Info,
                c"cross_repo.recovery_scan_complete",
                [(c"pending", &count_text(projects.len()))],
            );
        }
        true
    }

    fn retry_deadline(&self) -> u64 {
        deadline_after(RECOVERY_RETRY_MS)
    }

    fn check(&mut self, decide: fn(u8) -> Decision) -> Decision {
        let mut state = self.app.lock();
        let mut flags = 0;
        if self.app.stopping() {
            flags |= repair_recovery::STOPPING;
        }
        if std::mem::take(&mut state.recovery.requested) {
            flags |= repair_recovery::REQUESTED;
        }
        if self.projects.as_ref().is_some_and(Vec::is_empty) {
            flags |= repair_recovery::SETTLED;
        }
        let decision = decide(flags);
        if decision == Decision::Finish {
            self.projects = None;
            flush_memory_counters();
            state.recovery.done = true;
        }
        decision
    }

    fn wait_tick(&self, retry_at: u64) -> bool {
        if now_ms() >= retry_at {
            return true;
        }
        sleep_ms(LEASE_RETRY_MS);
        false
    }

    fn finish(&mut self) {
        self.projects = None;
        flush_memory_counters();
        self.app.lock().recovery.done = true;
    }
}

unsafe extern "C" fn recovery_thread(app: *mut c_void) -> *mut c_void {
    // SAFETY: the application joins this thread before it is freed.
    let app = unsafe { &*app.cast::<App>() };
    log(
        Level::Info,
        c"cross_repo.recovery_driver",
        [(c"implementation", c"rust")],
    );
    repair_recovery::run(&mut Recovery {
        app,
        projects: None,
    });
    ptr::null_mut()
}
