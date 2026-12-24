//! The C that index_repository calls, and owners for what it returns.

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_long, c_uint, c_void};
use std::path::PathBuf;
use std::{env, ptr};

use crate::ffi_output::{c_str, lend, lend_mut};
use crate::project_listing::native::NativeRecord;
use crate::request::{Owned, Reply, optional};

pub(super) const PATH_CAPACITY: usize = 1024;
/// The longest reason that the policy and the workspace boundary write.
pub(super) const ERROR_CAPACITY: usize = 1024;

const STORE_OK: c_int = 0;
const PATH_INFO_OK: c_int = 0;
const MKDIR_FOLLOW_OWNED: c_uint = 1;
const RECORD_OK: c_int = 1;
const RECORD_OUT_OF_MEMORY: c_int = -1;

type Text = *const c_char;
type Executor =
    unsafe extern "C" fn(*mut c_void, Text, Text, bool) -> *mut c_char;
type StatusProvider = unsafe extern "C" fn(*mut c_void, Text) -> *mut c_char;
type NamedOwner =
    unsafe extern "C" fn(*mut c_void, Text, *mut *mut c_char) -> bool;
type LogLine = unsafe extern "C" fn(Text, *mut c_void);
pub(super) type PublishGate = unsafe extern "C" fn(*mut c_void) -> bool;

/// `cbm_mcp_index_host_t`: what the server lends to one index request.
#[repr(C)]
struct NativeHost {
    session_root: Text,
    allowed_root: Text,
    config: *mut c_void,
    executor: Option<Executor>,
    executor_context: *mut c_void,
    status: Option<StatusProvider>,
    status_context: *mut c_void,
    named_owner: Option<NamedOwner>,
    named_owner_context: *mut c_void,
    log: Option<LogLine>,
    log_context: *mut c_void,
    /// An `atomic_int` that is not zero once the request is cancelled.
    cancelled: *mut c_void,
    /// The session chose its boundary, even if it chose to have none.
    has_policy: bool,
}

/// The server and its session. A watcher index has no server.
pub(super) struct Host {
    server: *mut c_void,
    native: NativeHost,
}

impl Host {
    /// # Safety
    /// `server` is NULL or outlives the host.
    pub(super) unsafe fn read(server: *mut c_void) -> Self {
        // SAFETY: Zero is a valid empty value of every field, and C fills them
        // from the live server. It accepts NULL.
        unsafe {
            let mut native: NativeHost = std::mem::zeroed();
            cbm_mcp_read_index_host(server, lend_mut(&mut native));
            Self { server, native }
        }
    }

    /// The root against which a relative path resolves.
    pub(super) fn session_root(&self) -> Option<&CStr> {
        // SAFETY: The server owns the string.
        unsafe { optional(self.native.session_root) }
            .filter(|root| self.native.has_policy && !root.is_empty())
    }

    /// Whether `path` may be indexed. A server without a session has the
    /// boundary of the process. The error holds at most `capacity` bytes.
    pub(super) fn allows(
        &self,
        path: &CStr,
        capacity: usize,
    ) -> Result<(), CString> {
        let process = env::var_os("CBM_ALLOWED_ROOT")
            .filter(|_| !self.native.has_policy)
            .and_then(|root| CString::new(root.into_encoded_bytes()).ok());
        let root = match &process {
            Some(root) => c_str(root),
            None => self.native.allowed_root,
        };
        let mut error = Buffer::new(capacity);
        // SAFETY: The strings are live, and C writes within the capacity.
        let allowed = unsafe {
            cbm_workspace_root_allowed(
                c_str(path),
                cbm_workspace_home_dir(),
                cbm_workspace_cache_dir(),
                root,
                error.as_mut_ptr(),
                capacity,
            )
        };
        if allowed { Ok(()) } else { Err(error.text()) }
    }

    pub(super) fn ignores_worktrees(&self) -> bool {
        // SAFETY: C reads a setting of the live server.
        unsafe { cbm_mcp_ignore_worktrees_enabled(self.server) }
    }

    pub(super) fn has_executor(&self) -> bool {
        self.native.executor.is_some()
    }

    pub(super) fn has_status(&self) -> bool {
        self.native.status.is_some()
    }

    /// Let the daemon index `root`. `None` when it could not start.
    pub(super) fn execute(
        &self,
        root: &CStr,
        args: &CStr,
        is_async: bool,
    ) -> Option<Reply> {
        let execute = self.native.executor?;
        let context = self.native.executor_context;
        // SAFETY: The daemon set the callback with its context. It borrows
        // both strings and returns an owned result.
        unsafe {
            Reply::owned(execute(context, c_str(root), c_str(args), is_async))
        }
    }

    pub(super) fn status(&self, project: &CStr) -> Option<Reply> {
        let status = self.native.status?;
        // SAFETY: As in `execute`.
        unsafe {
            Reply::owned(status(self.native.status_context, c_str(project)))
        }
    }

    /// The name under which the daemon watches `root`.
    pub(super) fn named_owner(
        &self,
        root: &CStr,
    ) -> Result<Option<CString>, ()> {
        let Some(resolve) = self.native.named_owner else {
            return Ok(None);
        };
        let mut owner = Owned(ptr::null_mut());
        // SAFETY: As in `execute`. C writes NULL or an owned string.
        let resolved = unsafe {
            resolve(self.native.named_owner_context, c_str(root), &mut owner.0)
        };
        if resolved { Ok(owner.text()) } else { Err(()) }
    }

    /// The limits in the settings.
    pub(super) fn configured_policy(&self) -> Result<Policy, CString> {
        let mut policy = Policy::default();
        let mut error = Buffer::new(256);
        // SAFETY: A configuration that is opened here is closed here. C fills
        // the policy, or the error within its capacity.
        let loaded = unsafe {
            let opened = if self.native.config.is_null() {
                cbm_config_open(cbm_resolve_cache_dir())
            } else {
                ptr::null_mut()
            };
            let config = if opened.is_null() {
                self.native.config
            } else {
                opened
            };
            let loaded = cbm_config_load_index_policy(
                config,
                lend_mut(&mut policy),
                error.as_mut_ptr(),
                error.capacity(),
            );
            cbm_config_close(opened);
            loaded
        };
        if loaded {
            Ok(policy)
        } else {
            Err(error.text())
        }
    }

    /// The doc_candidates setting, if the user set it to a boolean.
    pub(super) fn doc_candidates(&self) -> Option<bool> {
        let mut enabled = false;
        // SAFETY: C accepts a NULL configuration and writes the value.
        unsafe {
            cbm_config_get_bool_set(
                self.native.config,
                c"doc_candidates".as_ptr(),
                &mut enabled,
            )
        }
        .then_some(enabled)
    }

    /// Close the store that the server keeps, whose file an index replaces.
    pub(super) fn close_store(&self) {
        // SAFETY: C accepts NULL and closes the store of the live server.
        unsafe { cbm_mcp_invalidate_cached_store(self.server) };
    }

    /// Run one worker to its end. `None` when no process started. A
    /// cancellation stops the worker and all of its children first.
    pub(super) fn spawn_worker(
        &self,
        args: &CStr,
        policy: &Policy,
        marker: Option<&CStr>,
        quarantine: Option<&CStr>,
        started_ms: u64,
    ) -> (bool, Worker) {
        let path = |path: Option<&CStr>| path.map_or(ptr::null(), c_str);
        let mut worker = Worker::default();
        // SAFETY: Every string and the policy live for the call. The callback
        // and its context belong to the server. Drop releases the result.
        let status = unsafe {
            cbm_index_spawn_worker_with_policy_log_cancel(
                c_str(args),
                lend(policy),
                false,
                path(marker),
                path(quarantine),
                self.native.log,
                self.native.log_context,
                self.native.cancelled,
                started_ms,
                lend_mut(&mut *worker.0),
            )
        };
        (status == 0, worker)
    }

    /// Run the pipeline. One runs at a time in a process, and a cancellation
    /// of the request stops it.
    pub(super) fn run(&self, pipeline: &Pipeline) -> c_int {
        // SAFETY: Both handles are live, and the server drops its reference
        // before the pipeline ends.
        unsafe {
            cbm_pipeline_lock();
            cbm_pipeline_bind_cancel_flag(pipeline.0, self.native.cancelled);
            cbm_mcp_set_active_pipeline(self.server, pipeline.0);
            let status = cbm_pipeline_run(pipeline.0);
            cbm_mcp_set_active_pipeline(self.server, ptr::null_mut());
            cbm_pipeline_unlock();
            status
        }
    }
}

/// A buffer for a string that C writes.
pub(super) struct Buffer(Vec<u8>);

impl Buffer {
    pub(super) fn new(capacity: usize) -> Self {
        Self(vec![0; capacity])
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut c_char {
        self.0.as_mut_ptr().cast()
    }

    pub(super) fn capacity(&self) -> usize {
        self.0.len()
    }

    pub(super) fn text(&self) -> CString {
        CStr::from_bytes_until_nul(&self.0)
            .unwrap_or_default()
            .to_owned()
    }
}

/// Whether one resource has a limit, and which.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Limit {
    enabled: bool,
    value: u64,
}

/// `cbm_index_resource_policy_t`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Policy([Limit; 4]);

impl Policy {
    /// The policy in which `value` gives the text of every key.
    pub(super) fn parse(
        value: impl Fn(&CStr) -> Option<CString>,
    ) -> Result<Self, CString> {
        let mut policy = Self::default();
        let mut error = Buffer::new(256);
        // SAFETY: C fills the policy, or the error within its capacity.
        let valid = unsafe {
            cbm_index_policy_init(&mut policy);
            policy_keys().all(|key| {
                value(key).is_some_and(|value| {
                    cbm_index_policy_set(
                        lend_mut(&mut policy),
                        c_str(key),
                        c_str(&value),
                        error.as_mut_ptr(),
                        error.capacity(),
                    )
                })
            })
        };
        if valid { Ok(policy) } else { Err(error.text()) }
    }

    /// Every key with its text.
    pub(super) fn members(&self) -> Option<Vec<(&'static str, String)>> {
        policy_keys()
            .map(|key| {
                let mut value = Buffer::new(64);
                // SAFETY: C reads the policy and writes within the capacity.
                let written = unsafe {
                    cbm_index_policy_format(
                        lend(self),
                        c_str(key),
                        value.as_mut_ptr(),
                        value.capacity(),
                    )
                };
                let value = value.text().into_string().ok()?;
                written.then_some((key.to_str().ok()?, value))
            })
            .collect()
    }

    pub(super) fn limits_workers(&self) -> bool {
        // SAFETY: C reads the live policy.
        unsafe { cbm_index_policy_worker_enabled(lend(self)) }
    }
}

pub(super) fn policy_keys() -> impl Iterator<Item = &'static CStr> {
    // SAFETY: C returns a static string for every index below the count.
    unsafe {
        (0..cbm_index_policy_key_count())
            .map(|index| CStr::from_ptr(cbm_index_policy_key_at(index)))
    }
}

/// `cbm_index_resource_violation_t`. Resource 0 is none.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Violation {
    pub(super) resource: c_int,
    pub(super) observed: u64,
    pub(super) limit: u64,
}

impl Violation {
    pub(super) fn name(&self) -> &'static CStr {
        // SAFETY: C returns a static string for every value.
        unsafe { CStr::from_ptr(cbm_index_resource_name(self.resource)) }
    }

    pub(super) fn unit(&self) -> &'static CStr {
        // SAFETY: As in `name`.
        unsafe { CStr::from_ptr(cbm_index_resource_unit(self.resource)) }
    }

    pub(super) fn config_key(&self) -> &'static CStr {
        // SAFETY: As in `name`.
        unsafe { CStr::from_ptr(cbm_index_resource_config_key(self.resource)) }
    }
}

/// `cbm_proc_outcome_t`.
pub(super) const CLEAN: c_int = 0;
pub(super) const EXIT_NONZERO: c_int = 1;
pub(super) const CRASH: c_int = 2;
pub(super) const HANG: c_int = 3;
pub(super) const SPAWN_FAILED: c_int = 5;

pub(super) fn outcome_name(outcome: c_int) -> &'static CStr {
    // SAFETY: C returns a static string for every value.
    unsafe { CStr::from_ptr(cbm_proc_outcome_str(outcome)) }
}

/// `cbm_index_worker_result_t`.
#[repr(C)]
pub(super) struct WorkerResult {
    pub(super) outcome: c_int,
    exit_code: c_int,
    term_signal: c_int,
    pub(super) cancellation_requested: bool,
    forced: bool,
    pub(super) tree_quiesced: bool,
    pub(super) supervision_failed: bool,
    pub(super) response_missing: bool,
    last_phase: [c_char; 128],
    worker_log: [c_char; 4096],
    response_rejected: bool,
    pub(super) violation: Violation,
    pub(super) resource_probe_failed: bool,
    pub(super) publication_committed: bool,
    pub(super) response: *mut c_char,
}

impl WorkerResult {
    pub(super) fn last_phase(&self) -> &CStr {
        // SAFETY: C terminates the text in this array.
        unsafe { CStr::from_ptr(self.last_phase.as_ptr()) }
    }

    pub(super) fn worker_log(&self) -> &CStr {
        // SAFETY: C terminates the text in this array.
        unsafe { CStr::from_ptr(self.worker_log.as_ptr()) }
    }
}

/// The result of one worker, on the heap because of its size.
pub(super) struct Worker(Box<WorkerResult>);

impl Default for Worker {
    fn default() -> Self {
        // SAFETY: Zero is a valid empty value of every field.
        Self(Box::new(unsafe { std::mem::zeroed() }))
    }
}

impl Worker {
    pub(super) fn result(&self) -> &WorkerResult {
        &self.0
    }

    pub(super) fn take_response(&mut self) -> Option<Reply> {
        let response = std::mem::replace(&mut self.0.response, ptr::null_mut());
        // SAFETY: The response is NULL or owned, and this field gave it up.
        unsafe { Reply::owned(response) }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // SAFETY: C allocated what the result holds.
        unsafe { cbm_index_worker_result_free(lend_mut(&mut *self.0)) };
    }
}

/// A file that the pipeline left out on purpose: `cbm_ignored_file_t`.
#[repr(C)]
pub(super) struct Ignored {
    path: Text,
    reason: Text,
}

impl Ignored {
    pub(super) fn path(&self) -> &CStr {
        // SAFETY: The pipeline owns the string.
        unsafe { optional(self.path) }.unwrap_or_default()
    }

    pub(super) fn reason(&self) -> &CStr {
        // SAFETY: The pipeline owns the string.
        unsafe { optional(self.reason) }.unwrap_or_default()
    }
}

/// `cbm_file_error_t`.
#[repr(C)]
struct FileError {
    path: Text,
    reason: Text,
    phase: Text,
}

/// What one file lacks in the graph. Some phases are of indexed files.
pub(super) struct Gap<'a> {
    pub(super) path: &'a CStr,
    pub(super) reason: &'a CStr,
    pub(super) phase: &'a CStr,
}

pub(super) struct Pipeline(*mut c_void);

impl Pipeline {
    pub(super) fn new(root: &CStr, mode: c_int) -> Option<Self> {
        // SAFETY: C copies the root. NULL selects the default database.
        let pipeline =
            unsafe { cbm_pipeline_new(c_str(root), ptr::null(), mode) };
        (!pipeline.is_null()).then_some(Self(pipeline))
    }

    /// False for a name that is not valid.
    pub(super) fn set_project(&self, name: &CStr) -> bool {
        // SAFETY: The pipeline is live, and C copies the name.
        unsafe { cbm_pipeline_set_project_name(self.0, c_str(name)) }
    }

    pub(super) fn project(&self) -> CString {
        // SAFETY: The pipeline is live and owns the name.
        unsafe { optional(cbm_pipeline_project_name(self.0)) }
            .unwrap_or_default()
            .to_owned()
    }

    pub(super) fn configure(
        &self,
        background: bool,
        persistence: bool,
        policy: &Policy,
        gate: Option<PublishGate>,
        doc_candidates: Option<bool>,
    ) {
        // SAFETY: The pipeline is live. C copies the policy, and the gate
        // needs no context.
        unsafe {
            cbm_pipeline_set_background(self.0, background);
            cbm_pipeline_set_persistence(self.0, persistence);
            cbm_pipeline_set_resource_policy(self.0, lend(policy));
            if gate.is_some() {
                cbm_pipeline_set_publish_gate(self.0, gate, ptr::null_mut());
            }
            if let Some(enabled) = doc_candidates {
                cbm_pipeline_set_doc_candidates_enabled(self.0, enabled);
            }
        }
    }

    /// Directories that discovery skipped.
    pub(super) fn excluded(&self) -> Vec<&CStr> {
        let mut paths = ptr::null_mut();
        let mut count = 0;
        // SAFETY: The pipeline owns `count` live strings until it drops.
        unsafe {
            cbm_pipeline_get_excluded(self.0, &mut paths, &mut count);
            lent(paths.cast_const(), count)
                .iter()
                .map(|&path| optional(path).unwrap_or_default())
                .collect()
        }
    }

    /// Files that discovery left out, and how many there were in all.
    pub(super) fn ignored(&self) -> (&[Ignored], c_int) {
        let mut files = ptr::null_mut();
        let (mut count, mut total) = (0, 0);
        // SAFETY: As in `excluded`.
        unsafe {
            cbm_pipeline_get_ignored(self.0, &mut files, &mut count, &mut total);
            (lent(files.cast_const(), count), total)
        }
    }

    pub(super) fn gaps(&self) -> Vec<Gap<'_>> {
        let mut errors = ptr::null_mut();
        let mut count = 0;
        // SAFETY: As in `excluded`.
        unsafe {
            cbm_pipeline_get_file_errors(self.0, &mut errors, &mut count);
            lent(errors.cast_const(), count)
                .iter()
                .map(|error| Gap {
                    path: optional(error.path).unwrap_or_default(),
                    reason: optional(error.reason).unwrap_or_default(),
                    phase: optional(error.phase).unwrap_or_default(),
                })
                .collect()
        }
    }

    pub(super) fn violation(&self) -> Violation {
        let mut violation = Violation::default();
        // SAFETY: The pipeline is live, and C fills the record.
        unsafe {
            cbm_pipeline_get_resource_violation(
                self.0,
                lend_mut(&mut violation),
            );
        }
        violation
    }

    /// The nodes and edges that this run wrote, or -1.
    pub(super) fn committed(&self) -> (c_int, c_int) {
        let (mut nodes, mut edges) = (-1, -1);
        // SAFETY: The pipeline is live, and C writes both numbers.
        unsafe {
            cbm_pipeline_get_committed_counts(
                self.0,
                lend_mut(&mut nodes),
                lend_mut(&mut edges),
            );
        }
        (nodes, edges)
    }

    pub(super) fn migrated_format(&self) -> bool {
        // SAFETY: The pipeline is live.
        unsafe { cbm_pipeline_had_format_migration(self.0) }
    }

    /// The route of the run, and why a full build was needed.
    pub(super) fn route(&self) -> (Option<&CStr>, Option<&CStr>) {
        let mut reason = ptr::null();
        // SAFETY: The pipeline is live, and C writes the reason. Both strings
        // are literals.
        unsafe {
            let route = cbm_pipeline_route(self.0, lend_mut(&mut reason));
            (optional(route), optional(reason))
        }
    }

    /// Why this run could not export the artifact.
    pub(super) fn export_error(&self) -> &CStr {
        // SAFETY: The pipeline owns the string until it drops.
        unsafe { optional(cbm_pipeline_export_error(self.0)) }
            .unwrap_or_default()
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        if worker_active() {
            // The process ends right after the reply, and freeing the graph of
            // a large repository piece by piece takes minutes.
            log(
                Level::Info,
                c"index.worker.fast_exit",
                &[(c"skip", c"pipeline_free")],
            );
        } else {
            // SAFETY: This guard is the only owner of the handle.
            unsafe { cbm_pipeline_free(self.0) };
        }
    }
}

/// # Safety
/// `rows` is NULL or has `count` elements that live for `'a`.
unsafe fn lent<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
    match usize::try_from(count) {
        // SAFETY: The caller lends this many elements.
        Ok(count) if !rows.is_null() => unsafe {
            std::slice::from_raw_parts(rows, count)
        },
        _ => &[],
    }
}

/// `cbm_store_t` counts. A negative number is a failed read.
pub(super) fn counts(store: *mut c_void, project: &CStr) -> (c_int, c_int) {
    // SAFETY: The caller holds the live store.
    unsafe {
        (
            cbm_store_count_nodes(store, c_str(project)),
            cbm_store_count_edges(store, c_str(project)),
        )
    }
}

pub(super) fn checkpoint(store: *mut c_void) {
    // SAFETY: The caller holds the live store.
    unsafe { cbm_store_checkpoint(store) };
}

/// Whether files changed while the run that made this index read them.
pub(super) fn inputs_moved(store: *mut c_void, project: &CStr) -> bool {
    // SAFETY: The caller holds the live store.
    unsafe { cbm_store_inputs_moved(store, c_str(project)) }
}

/// How many files the index of `project` has.
pub(super) fn indexed_files(
    store: *mut c_void,
    project: &CStr,
) -> Option<c_int> {
    let mut hashes = ptr::null_mut();
    let mut count = 0;
    // SAFETY: The caller holds the live store. C returns rows that it also
    // releases.
    unsafe {
        let status = cbm_store_get_file_hashes(
            store,
            c_str(project),
            &mut hashes,
            &mut count,
        );
        (status == STORE_OK).then(|| {
            cbm_store_free_file_hashes(hashes, count);
            count
        })
    }
}

/// Whether the store has far fewer nodes than the run committed.
pub(super) fn lost_nodes(committed: c_int, stored: c_int) -> bool {
    const FLOOR: c_int = 50;
    // SAFETY: C compares numbers and reads a setting.
    unsafe {
        cbm_dump_verify_is_degraded(
            committed,
            stored,
            cbm_dump_verify_min_ratio(),
            FLOOR,
        )
    }
}

pub(super) fn has_adr(store: *mut c_void, project: &CStr, root: &CStr) -> bool {
    // SAFETY: C accepts a NULL store and reads both strings.
    unsafe { cbm_mcp_project_has_adr(store, c_str(project), c_str(root)) }
}

pub(super) fn has_artifact(root: &CStr) -> bool {
    // SAFETY: C reads the terminated path.
    unsafe { cbm_artifact_exists(c_str(root)) }
}

/// Start the first index of `project` from the artifact in the checkout.
///
/// Nothing checks that the rows of an artifact describe the code. A row counts
/// as current only when the local git proves that its file did not change since
/// a commit in this clone. The next run parses the other files again. A failure
/// here only costs that work.
pub(super) fn import_artifact(project: &CStr, root: &CStr) {
    let database = database_path(project);
    // SAFETY: C reads terminated strings.
    unsafe {
        if cbm_file_size(c_str(&database)) >= 0 || !has_artifact(root) {
            return;
        }
        log(
            Level::Info,
            c"index.artifact_bootstrap",
            &[(c"project", project)],
        );
        if cbm_artifact_import(c_str(root), c_str(&database)) == 0 {
            cbm_artifact_reconcile_hashes(
                c_str(root),
                c_str(&database),
                c_str(project),
            );
        }
    }
}

pub(super) fn database_path(project: &CStr) -> CString {
    let mut path = Buffer::new(PATH_CAPACITY);
    // SAFETY: C writes a terminated path within the capacity.
    unsafe {
        cbm_mcp_project_db_path(
            c_str(project),
            path.as_mut_ptr(),
            path.capacity(),
        );
    }
    path.text()
}

/// `cbm_project_t`.
#[repr(C)]
struct StoredProject {
    name: Text,
    indexed_at: Text,
    root_path: Text,
}

/// The directory that the index of `project` describes. This opens the
/// database only to read, and never touches the store that the server keeps.
pub(super) fn stored_root(project: &CStr) -> Option<CString> {
    let path = database_path(project);
    if path.is_empty() {
        return None;
    }
    // SAFETY: C returns a store that is closed here, and fills a record whose
    // strings are copied before C releases them.
    unsafe {
        let store = cbm_store_open_path_query(c_str(&path));
        if store.is_null() {
            return None;
        }
        let mut row = StoredProject {
            name: ptr::null(),
            indexed_at: ptr::null(),
            root_path: ptr::null(),
        };
        let found =
            cbm_store_get_project(store, c_str(project), lend_mut(&mut row))
                == STORE_OK;
        let root = optional(row.root_path)
            .filter(|_| found)
            .map(CStr::to_owned);
        cbm_project_free_fields(&mut row);
        cbm_store_close(store);
        root
    }
}

/// Whether `project` has an index that can answer now.
pub(super) fn is_servable(project: &CStr) -> bool {
    stored_root(project).is_some_and(|root| !root.is_empty())
}

pub(super) fn file_exists(path: &CStr) -> bool {
    // SAFETY: C reads the terminated path.
    unsafe { cbm_file_exists(c_str(path)) }
}

pub(super) fn is_directory(path: &CStr) -> bool {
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
    unsafe extern "C" {
        fn cbm_path_info_utf8(path: Text, out: *mut PathInfo) -> c_int;
    }
    let mut info = PathInfo::default();
    // SAFETY: C reads the path and fills the record.
    let status = unsafe { cbm_path_info_utf8(c_str(path), &mut info) };
    status == PATH_INFO_OK && info.is_directory
}

/// Name and root of one database in the cache directory. `Err` means that
/// memory ran out, and `None` that the file holds no project.
pub(super) fn project_record(
    directory: &CStr,
    file: &CStr,
) -> Result<Option<(CString, CString)>, ()> {
    let mut record = NativeRecord::default();
    // SAFETY: C reads the strings and fills an empty record, whose drop
    // releases it.
    let status = unsafe {
        cbm_mcp_read_project_record_identity(
            c_str(directory),
            c_str(file),
            0,
            lend_mut(&mut record),
        )
    };
    match status {
        RECORD_OK => {
            let (name, root, _) = record.identity();
            Ok(Some((name.to_owned(), root.to_owned())))
        }
        RECORD_OUT_OF_MEMORY => Err(()),
        _ => Ok(None),
    }
}

pub(super) fn is_project_database(file: &CStr) -> bool {
    // SAFETY: C reads the terminated name.
    unsafe { cbm_is_project_index_db(c_str(file)) }
}

/// The directory of the project databases.
pub(super) fn database_directory() -> CString {
    let mut path = Buffer::new(PATH_CAPACITY);
    // SAFETY: C writes a terminated path within the capacity.
    unsafe { cbm_mcp_cache_dir(path.as_mut_ptr(), path.capacity()) };
    path.text()
}

/// `logs` in the cache directory, which this creates.
pub(super) fn log_directory() -> Option<CString> {
    // SAFETY: C returns NULL or a string that lives as long as the process,
    // and reads the path it creates.
    unsafe {
        let cache = optional(cbm_resolve_cache_dir())?;
        let mut path = [cache.to_bytes(), b"/logs"].concat();
        path.truncate(PATH_CAPACITY - 1);
        let path = CString::new(path).ok()?;
        cbm_mkdir_p_ex(c_str(&path), 0o755, MKDIR_FOLLOW_OWNED);
        Some(path)
    }
}

pub(super) fn is_valid_name(name: &CStr) -> bool {
    // SAFETY: C reads the terminated name.
    unsafe { cbm_validate_project_name(c_str(name)) }
}

pub(super) fn name_from_path(root: &CStr) -> Option<CString> {
    // SAFETY: C reads the path and returns an owned string.
    Owned(unsafe { cbm_project_name_from_path(c_str(root)) }).text()
}

/// The key of a project. `None` when the name is not valid.
pub(super) fn project_key(
    root: Option<&CStr>,
    name: Option<&CStr>,
) -> Option<CString> {
    let text = |text: Option<&CStr>| text.map_or(ptr::null(), c_str);
    // SAFETY: C accepts NULL for either and returns an owned string.
    Owned(unsafe { cbm_project_name_with_override(text(root), text(name)) })
        .text()
}

pub(super) fn normalize_separators(path: CString) -> CString {
    let path = Owned(path.into_raw_c());
    // SAFETY: C changes bytes of the live string in place.
    unsafe { cbm_normalize_path_sep(path.0) };
    path.text().unwrap_or_default()
}

/// The path without links, or `path` itself when it does not exist.
pub(super) fn canonical(path: CString) -> CString {
    // SAFETY: C takes over the string and returns an owned one.
    Owned(unsafe { cbm_mcp_canonicalize_repo_path_if_exists(path.into_raw_c()) })
        .text()
        .unwrap_or_default()
}

pub(super) fn is_absolute(path: &CStr) -> bool {
    // SAFETY: C reads the terminated path.
    unsafe { cbm_mcp_repo_path_is_absolute(c_str(path)) }
}

pub(super) fn is_linked_worktree(root: &CStr) -> bool {
    // SAFETY: C reads the terminated path.
    unsafe { cbm_git_is_linked_worktree(c_str(root)) }
}

trait IntoC {
    fn into_raw_c(self) -> *mut c_char;
}

impl IntoC for CString {
    /// A copy that C can release.
    fn into_raw_c(self) -> *mut c_char {
        // SAFETY: C copies the terminated string.
        unsafe { cbm_mcp_heap_strdup(c_str(&self)) }
    }
}

/// Whether this process is a worker that a supervisor started.
pub(super) fn worker_active() -> bool {
    // SAFETY: C reads the role of this process.
    unsafe { cbm_index_worker_active() }
}

/// Whether an index must run in a worker process.
pub(super) fn must_supervise() -> bool {
    // SAFETY: C reads the role of this process.
    unsafe { cbm_index_supervisor_should_wrap() }
}

/// The check before a worker with limits replaces the index. The supervisor
/// can stop the worker until then, and not after.
pub(super) fn publish_gate() -> Option<PublishGate> {
    unsafe extern "C" fn claim(_: *mut c_void) -> bool {
        // SAFETY: C creates the fence file of this process.
        unsafe { cbm_index_worker_claim_publication() }
    }
    // SAFETY: C returns NULL or the path of the fence.
    let fence = unsafe { cbm_index_worker_publish_fence() };
    (!fence.is_null()).then_some(claim)
}

pub(super) fn now_ms() -> u64 {
    // SAFETY: C reads the clock of the supervisor.
    unsafe { cbm_index_worker_now_ms() }
}

/// The memory budget and the highest resident memory, in MiB.
pub(super) fn memory() -> (c_int, c_int) {
    const MIB: usize = 1024 * 1024;
    // SAFETY: C reads two numbers.
    unsafe {
        (
            (cbm_mem_budget() / MIB) as c_int,
            (cbm_mem_peak_rss() / MIB) as c_int,
        )
    }
}

/// Give the memory of a large index back to the system.
pub(super) fn collect_memory() {
    // SAFETY: C asks the allocator to release free pages.
    unsafe { cbm_mem_collect() };
}

/// The integer in an environment variable.
pub(super) fn environment_number(name: &CStr) -> Option<c_long> {
    let mut value = 0;
    // SAFETY: C reads the name and writes the value.
    unsafe { cbm_env_long(c_str(name), &mut value) }.then_some(value)
}

/// The first 63 bytes of an environment variable, for a log line.
pub(super) fn environment_text(name: &CStr) -> CString {
    let mut value = Buffer::new(64);
    // SAFETY: C writes a terminated string within the capacity.
    let found = unsafe {
        !cbm_safe_getenv(
            c_str(name),
            value.as_mut_ptr(),
            value.capacity(),
            ptr::null(),
        )
        .is_null()
    };
    if found {
        value.text()
    } else {
        CString::default()
    }
}

/// A path for the standard library.
pub(super) fn os_path(path: &CStr) -> PathBuf {
    #[cfg(unix)]
    let path =
        <OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(path.to_bytes());
    #[cfg(not(unix))]
    let path = path.to_string_lossy();
    #[cfg(not(unix))]
    let path = OsStr::new(&*path);
    PathBuf::from(path)
}

#[derive(Clone, Copy)]
#[repr(i32)]
pub(super) enum Level {
    Info = 1,
    Warn = 2,
    Error = 3,
}

const MAX_FIELDS: usize = 4;

pub(super) fn log(level: Level, event: &CStr, fields: &[(&CStr, &CStr)]) {
    assert!(fields.len() <= MAX_FIELDS);
    let mut texts = [ptr::null(); 2 * MAX_FIELDS];
    let pairs = fields.iter().flat_map(|&(key, value)| [key, value]);
    for (slot, text) in texts.iter_mut().zip(pairs) {
        *slot = c_str(text);
    }
    let [a, b, c, d, e, f, g, h] = texts;
    let end = ptr::null::<c_char>();
    // SAFETY: The texts are live, and the list ends at the first NULL key.
    unsafe {
        cbm_log(level as c_int, c_str(event), a, b, c, d, e, f, g, h, end);
    }
}

/// `cbm_cross_repo_skip_t`.
#[repr(C)]
struct NativeSkip {
    project: Text,
    reason: Text,
}

/// `cbm_cross_repo_result_t`.
#[repr(C)]
pub(super) struct CrossRepo {
    pub(super) http: c_int,
    pub(super) asynchronous: c_int,
    pub(super) channel: c_int,
    pub(super) grpc: c_int,
    pub(super) graphql: c_int,
    pub(super) trpc: c_int,
    pub(super) projects_scanned: c_int,
    pub(super) elapsed_ms: f64,
    pub(super) failed: bool,
    pub(super) no_targets: bool,
    pub(super) cancelled: bool,
    pub(super) partial_results: bool,
    skipped: *mut NativeSkip,
    skipped_count: c_int,
}

impl CrossRepo {
    /// Link `project` to each target, or to every project for `*`.
    pub(super) fn link(
        host: &Host,
        project: &CStr,
        targets: &[CString],
    ) -> Self {
        let targets: Vec<Text> =
            targets.iter().map(|target| c_str(target)).collect();
        let (targets, count) = crate::request::lend(&targets);
        // SAFETY: C borrows the strings for the call, and Drop releases the
        // result.
        unsafe {
            cbm_cross_repo_match_cancellable(
                c_str(project),
                targets,
                count,
                host.native.cancelled,
            )
        }
    }

    /// The projects that could not be linked, and why.
    pub(super) fn skipped(&self) -> impl Iterator<Item = (&CStr, &CStr)> {
        // SAFETY: The result owns this many rows and their strings.
        unsafe {
            lent(self.skipped.cast_const(), self.skipped_count)
                .iter()
                .map(|skip| {
                    (
                        optional(skip.project).unwrap_or_default(),
                        optional(skip.reason).unwrap_or_default(),
                    )
                })
        }
    }
}

impl Drop for CrossRepo {
    fn drop(&mut self) {
        // SAFETY: C allocated what the result holds.
        unsafe { cbm_cross_repo_result_free(self) };
    }
}

// Other modules declare the same C handles with their own opaque types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_read_index_host(server: *mut c_void, host: *mut NativeHost);
    fn cbm_mcp_set_active_pipeline(server: *mut c_void, pipeline: *mut c_void);
    fn cbm_mcp_invalidate_cached_store(server: *mut c_void);
    fn cbm_mcp_ignore_worktrees_enabled(server: *const c_void) -> bool;
    fn cbm_mcp_heap_strdup(text: Text) -> *mut c_char;
    fn cbm_mcp_canonicalize_repo_path_if_exists(
        path: *mut c_char,
    ) -> *mut c_char;
    fn cbm_mcp_repo_path_is_absolute(path: Text) -> bool;
    fn cbm_mcp_cache_dir(out: *mut c_char, capacity: usize) -> Text;
    fn cbm_mcp_project_db_path(
        project: Text,
        out: *mut c_char,
        capacity: usize,
    ) -> Text;
    fn cbm_mcp_project_has_adr(
        store: *mut c_void,
        project: Text,
        root: Text,
    ) -> bool;
    fn cbm_mcp_read_project_record_identity(
        directory: Text,
        file: Text,
        size_bytes: i64,
        record: *mut NativeRecord,
    ) -> c_int;
    fn cbm_workspace_root_allowed(
        path: Text,
        home: Text,
        cache: Text,
        configured_root: Text,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_workspace_home_dir() -> Text;
    fn cbm_workspace_cache_dir() -> Text;
    fn cbm_validate_project_name(name: Text) -> bool;
    fn cbm_project_name_from_path(path: Text) -> *mut c_char;
    fn cbm_project_name_with_override(root: Text, name: Text) -> *mut c_char;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    fn cbm_is_project_index_db(file: Text) -> bool;
    fn cbm_git_is_linked_worktree(path: Text) -> bool;
    fn cbm_file_exists(path: Text) -> bool;
    fn cbm_file_size(path: Text) -> i64;
    fn cbm_mkdir_p_ex(path: Text, mode: c_int, policy: c_uint) -> bool;
    fn cbm_resolve_cache_dir() -> Text;
    fn cbm_env_long(name: Text, out: *mut c_long) -> bool;
    fn cbm_safe_getenv(
        name: Text,
        out: *mut c_char,
        capacity: usize,
        fallback: Text,
    ) -> Text;
    fn cbm_log(level: c_int, event: Text, ...);
    fn cbm_mem_budget() -> usize;
    fn cbm_mem_peak_rss() -> usize;
    fn cbm_mem_collect();

    fn cbm_config_open(directory: Text) -> *mut c_void;
    fn cbm_config_close(config: *mut c_void);
    fn cbm_config_get_bool_set(
        config: *mut c_void,
        key: Text,
        out: *mut bool,
    ) -> bool;
    fn cbm_config_load_index_policy(
        config: *mut c_void,
        policy: *mut Policy,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_index_policy_init(policy: *mut Policy);
    fn cbm_index_policy_worker_enabled(policy: *const Policy) -> bool;
    fn cbm_index_policy_key_count() -> usize;
    fn cbm_index_policy_key_at(index: usize) -> Text;
    fn cbm_index_policy_set(
        policy: *mut Policy,
        key: Text,
        value: Text,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_index_policy_format(
        policy: *const Policy,
        key: Text,
        out: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn cbm_index_resource_name(resource: c_int) -> Text;
    fn cbm_index_resource_unit(resource: c_int) -> Text;
    fn cbm_index_resource_config_key(resource: c_int) -> Text;

    fn cbm_proc_outcome_str(outcome: c_int) -> Text;
    fn cbm_index_worker_active() -> bool;
    fn cbm_index_supervisor_should_wrap() -> bool;
    fn cbm_index_worker_publish_fence() -> Text;
    fn cbm_index_worker_claim_publication() -> bool;
    fn cbm_index_worker_now_ms() -> u64;
    fn cbm_index_spawn_worker_with_policy_log_cancel(
        args: Text,
        policy: *const Policy,
        single_thread: bool,
        marker: Text,
        quarantine: Text,
        log: Option<LogLine>,
        log_context: *mut c_void,
        cancelled: *const c_void,
        started_ms: u64,
        result: *mut WorkerResult,
    ) -> c_int;
    fn cbm_index_worker_result_free(result: *mut WorkerResult);

    fn cbm_pipeline_new(root: Text, database: Text, mode: c_int) -> *mut c_void;
    fn cbm_pipeline_free(pipeline: *mut c_void);
    fn cbm_pipeline_set_project_name(pipeline: *mut c_void, name: Text) -> bool;
    fn cbm_pipeline_project_name(pipeline: *const c_void) -> Text;
    fn cbm_pipeline_set_background(pipeline: *mut c_void, background: bool);
    fn cbm_pipeline_set_persistence(pipeline: *mut c_void, enabled: bool);
    fn cbm_pipeline_set_resource_policy(
        pipeline: *mut c_void,
        policy: *const Policy,
    );
    fn cbm_pipeline_set_publish_gate(
        pipeline: *mut c_void,
        gate: Option<PublishGate>,
        context: *mut c_void,
    );
    pub(super) fn cbm_pipeline_set_doc_candidates_enabled(
        pipeline: *mut c_void,
        enabled: bool,
    );
    fn cbm_pipeline_lock();
    fn cbm_pipeline_unlock();
    fn cbm_pipeline_bind_cancel_flag(
        pipeline: *mut c_void,
        cancelled: *mut c_void,
    );
    fn cbm_pipeline_run(pipeline: *mut c_void) -> c_int;
    fn cbm_pipeline_get_excluded(
        pipeline: *const c_void,
        paths: *mut *mut Text,
        count: *mut c_int,
    );
    fn cbm_pipeline_get_ignored(
        pipeline: *const c_void,
        files: *mut *mut Ignored,
        count: *mut c_int,
        total: *mut c_int,
    );
    fn cbm_pipeline_get_file_errors(
        pipeline: *const c_void,
        errors: *mut *mut FileError,
        count: *mut c_int,
    );
    fn cbm_pipeline_get_resource_violation(
        pipeline: *const c_void,
        violation: *mut Violation,
    );
    fn cbm_pipeline_get_committed_counts(
        pipeline: *const c_void,
        nodes: *mut c_int,
        edges: *mut c_int,
    );
    fn cbm_pipeline_had_format_migration(pipeline: *const c_void) -> bool;
    fn cbm_pipeline_route(pipeline: *const c_void, reason: *mut Text) -> Text;
    fn cbm_pipeline_export_error(pipeline: *const c_void) -> Text;

    fn cbm_dump_verify_min_ratio() -> f64;
    fn cbm_dump_verify_is_degraded(
        committed: c_int,
        stored: c_int,
        ratio: f64,
        floor: c_int,
    ) -> bool;
    fn cbm_artifact_exists(root: Text) -> bool;
    fn cbm_artifact_import(root: Text, database: Text) -> c_int;
    fn cbm_artifact_reconcile_hashes(
        root: Text,
        database: Text,
        project: Text,
    ) -> c_int;
    fn cbm_store_open_path_query(path: Text) -> *mut c_void;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_store_get_project(
        store: *mut c_void,
        project: Text,
        out: *mut StoredProject,
    ) -> c_int;
    fn cbm_project_free_fields(project: *mut StoredProject);
    fn cbm_store_count_nodes(store: *mut c_void, project: Text) -> c_int;
    fn cbm_store_count_edges(store: *mut c_void, project: Text) -> c_int;
    fn cbm_store_inputs_moved(store: *mut c_void, project: Text) -> bool;
    fn cbm_store_checkpoint(store: *mut c_void) -> c_int;
    fn cbm_store_get_file_hashes(
        store: *mut c_void,
        project: Text,
        hashes: *mut *mut c_void,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_free_file_hashes(hashes: *mut c_void, count: c_int);

    fn cbm_cross_repo_match_cancellable(
        project: Text,
        targets: *const Text,
        count: c_int,
        cancelled: *const c_void,
    ) -> CrossRepo;
    fn cbm_cross_repo_result_free(result: *mut CrossRepo);
}
