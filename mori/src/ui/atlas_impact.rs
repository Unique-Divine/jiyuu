//! On-demand impact of one selection: reverse dependency paths in the graph,
//! and files that changed together in git. The two are separate evidence.
//!
//! One worker thread keeps the single HTTP listener responsive. It reads the
//! graph in one transaction, and runs git without a shell or the network.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::io;
use std::marker::PhantomData;
use std::panic;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rusqlite::{Connection, Row, ffi, params};
use serde::Serialize;

use crate::ffi_output;
use crate::ui_atlas::{
    OtherText, Store, Text, c_bytes, column, int, json, now, reply_to_c,
    sql_text,
};
use crate::ui_handler::{QueryStore, cache_path};

const SEEDS: usize = 128;
const VISITS: usize = 600;
const EDGES: usize = 3000;
const DEPTH: i32 = 4;
const SHOWN: usize = 60;
const COMMITS: usize = 200;
const SHOWN_COMMITS: usize = 12;
/// A commit with more files says little about any pair of them.
const MASS_FILES: usize = 30;
const COFILES: usize = 300;
const SHOWN_COFILES: usize = 15;
const COMMIT_REFS: usize = 5;
const WINDOW_DAYS: i32 = 548;
const SECONDS: i64 = 8;
const CACHE_SECONDS: i64 = 30;
const OUTPUT_CAP: u64 = 8 * 1024 * 1024;
const PROGRESS_OPS: c_int = 10_000;
/// The default of `cbm_thread_create`.
const STACK: usize = 8 * 1024 * 1024;

const PENDING: &[u8] = br#"{"status":"pending"}"#;
const BUSY: &[u8] = br#"{"status":"busy"}"#;
const BAD_PATH: &[u8] =
    br#"{"status":"failed","error":"A relative indexed file path is required."}"#;
const NO_INDEX: &[u8] =
    br#"{"status":"failed","error":"Persistent index required."}"#;
const NO_WORKER: &[u8] =
    br#"{"status":"failed","error":"Analysis worker unavailable."}"#;
const UNREADABLE: &[u8] =
    br#"{"status":"failed","error":"Impact snapshot could not be read."}"#;

unsafe extern "C" {
    fn cbm_is_test_file_path(path: *const c_char) -> bool;
    fn cbm_store_generation(
        store: *mut c_void,
        buffer: *mut c_char,
        len: usize,
    ) -> c_int;
    fn cbm_store_db_path(store: *const c_void) -> *const c_char;
    fn cbm_store_coverage_meta_get(
        store: *mut c_void,
        project: *const c_char,
        meta: *mut CoverageMeta,
    ) -> c_int;
    fn cbm_store_coverage_meta_clear(meta: *mut CoverageMeta);
    fn cbm_mem_class_flush_thread();
    fn cbm_subprocess_spawn(
        options: *const ProcessOptions,
        process: *mut *mut c_void,
    ) -> c_int;
    fn cbm_subprocess_poll(
        process: *mut c_void,
        result: *mut ProcessResult,
    ) -> c_int;
    fn cbm_subprocess_request_cancel(process: *mut c_void) -> bool;
    fn cbm_subprocess_destroy(process: *mut c_void);
    #[cfg(windows)]
    fn cbm_find_cli(name: *const c_char, home: *const c_char) -> *const c_char;
    #[cfg(windows)]
    fn cbm_mkdtemp(template: *mut c_char) -> *mut c_char;
}
#[cfg(unix)]
use libc::mkdtemp as cbm_mkdtemp;

/// `cbm_coverage_meta_t` in `src/store/store.h`.
#[repr(C)]
struct CoverageMeta {
    project: *const c_char,
    generation: *const c_char,
    index_mode: *const c_char,
    recorded_at: *const c_char,
    recording_status: *const c_char,
    ignored_files_stored: c_int,
    ignored_files_total: c_int,
    coverage_version: c_int,
    hash_records_complete: bool,
    unresolved_calls_complete: bool,
    indexed_checkout_sha: *const c_char,
}

/// `cbm_proc_opts_t` in `src/foundation/subprocess.h`.
#[repr(C)]
struct ProcessOptions<'a> {
    bin: *const c_char,
    argv: *const *const c_char,
    env_overrides: *const *const c_char,
    windows_cmd_payload: *const c_char,
    log_file: *const c_char,
    on_log_line: Option<unsafe extern "C" fn(*const c_char, *mut c_void)>,
    log_context: *mut c_void,
    quiet_timeout_ms: c_int,
    cancel_grace_ms: c_int,
    memory_limit_bytes: usize,
    delete_log_on_exit: bool,
    strip_git_repo_env: bool,
    stdout_file: *const c_char,
    stdin_file: *const c_char,
    strings: PhantomData<&'a CStr>,
}

/// `cbm_proc_result_t` in `src/foundation/subprocess.h`.
#[repr(C)]
#[derive(Default)]
struct ProcessResult {
    outcome: c_int,
    exit_code: c_int,
    term_signal: c_int,
    cancellation_requested: bool,
    forced: bool,
    tree_quiesced: bool,
    supervision_failed: bool,
    job_memory_limit_bytes: usize,
    peak_job_memory_bytes: usize,
    job_memory_available: bool,
}

const PROCESS_CLEAN: c_int = 0;
const POLL_RUNNING: c_int = 0;
const POLL_TERMINAL: c_int = 1;

static CANCELLED: AtomicBool = AtomicBool::new(false);

/// A relative path without `..` parts, drive letters or control bytes.
fn valid_path(path: &[u8]) -> bool {
    !path.is_empty()
        && path.len() < 1024
        && path[0] != b'/'
        && !path
            .iter()
            .any(|&byte| byte == b'\\' || byte == b':' || byte < 32)
        && path.split(|&byte| byte == b'/').all(|part| part != b"..")
}

fn is_test_file(path: &Text) -> bool {
    CString::new(&*path.0).is_ok_and(|path| {
        // SAFETY: the check reads a NUL-terminated string.
        unsafe { cbm_is_test_file_path(ffi_output::c_str(&path)) }
    })
}

/// Stops the connection's queries at the deadline, until dropped.
struct QueryDeadline<'a> {
    db: &'a Connection,
    _deadline: Box<i64>,
}

impl<'a> QueryDeadline<'a> {
    fn new(db: &'a Connection, deadline: i64) -> Self {
        unsafe extern "C" fn expired(deadline: *mut c_void) -> c_int {
            // SAFETY: SQLite passes the box this guard holds.
            c_int::from(now() >= unsafe { *deadline.cast::<i64>() })
        }

        let mut deadline = Box::new(deadline);
        // SAFETY: the box outlives the handler, which drop() removes.
        unsafe {
            ffi::sqlite3_progress_handler(
                db.handle(),
                PROGRESS_OPS,
                Some(expired),
                (&raw mut *deadline).cast(),
            );
        }
        Self {
            db,
            _deadline: deadline,
        }
    }
}

impl Drop for QueryDeadline<'_> {
    fn drop(&mut self) {
        // SAFETY: this removes the handler before its deadline is freed.
        unsafe {
            ffi::sqlite3_progress_handler(
                self.db.handle(),
                0,
                None,
                ptr::null_mut(),
            );
        }
    }
}

#[derive(Serialize)]
struct Symbol {
    id: i64,
    name: Text,
    qualified_name: Text,
    file_path: Text,
    line: i32,
}

impl Symbol {
    fn read(row: &Row<'_>) -> Self {
        let text =
            |index, max| Text::cut(column(row, index).unwrap_or_default(), max);
        Self {
            id: int(row, 0),
            name: text(1, 191),
            qualified_name: text(2, 767),
            file_path: text(3, 1023),
            line: int(row, 4) as i32,
        }
    }
}

/// The edge a visited node depends on the selection through.
struct Step {
    parent: usize,
    edge_id: i64,
    kind: Text,
}

struct Visit {
    symbol: Symbol,
    distance: i32,
    step: Option<Step>,
}

#[derive(Serialize)]
struct PathEdge<'a> {
    edge_id: i64,
    #[serde(rename = "type")]
    kind: &'a Text,
    from: &'a Symbol,
    to: &'a Symbol,
}

/// A dependent, with the edges that lead from it to the selection. IMPORTS
/// is a dependency, never a data flow.
#[derive(Serialize)]
struct Finding<'a> {
    #[serde(flatten)]
    symbol: &'a Symbol,
    distance: i32,
    test_candidate: bool,
    path: Vec<PathEdge<'a>>,
}

#[derive(Serialize)]
struct Structural<'a> {
    findings: Vec<Finding<'a>>,
    basis: &'static str,
    max_depth: i32,
    visit_cap: usize,
    result_cap: usize,
    available: bool,
    seed_count: usize,
    reachable: usize,
    direct: usize,
    test_candidates: usize,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

/// The nodes a breadth-first walk reached, seeds first.
#[derive(Default)]
struct Walk {
    visits: Vec<Visit>,
    seeds: usize,
    capped: bool,
    failed: bool,
}

impl Walk {
    fn run(
        db: &Connection,
        project: &[u8],
        file: &[u8],
        selection: &Selection<'_>,
        deadline: i64,
    ) -> Self {
        let mut walk = Self::default();
        let _guard = QueryDeadline::new(db, deadline);
        if walk.seed(db, project, file, selection).is_err() {
            walk.failed = true;
        }
        walk.seeds = walk.visits.len();
        if !walk.failed && walk.follow(db, project, deadline).is_err() {
            walk.failed = true;
        }
        walk
    }

    fn seed(
        &mut self,
        db: &Connection,
        project: &[u8],
        file: &[u8],
        selection: &Selection<'_>,
    ) -> rusqlite::Result<()> {
        let mut statement = db.prepare(
            "SELECT id,name,qualified_name,file_path,start_line FROM nodes \
             WHERE project=?1 AND file_path=?2 AND \
             ((?3<0 AND ?4='') OR id=?3 OR (?4<>'' AND qualified_name=?4)) \
             ORDER BY CASE WHEN label IN ('File','Module') THEN 0 \
             WHEN label IN ('Function','Method') THEN 1 ELSE 2 END,id \
             LIMIT 129",
        )?;
        let mut rows = statement.query(params![
            sql_text(project),
            sql_text(file),
            selection.node_id,
            sql_text(selection.qualified_name)
        ])?;
        while let Some(row) = rows.next()? {
            if self.visits.len() == SEEDS {
                self.capped = true;
                break;
            }
            self.visits.push(Visit {
                symbol: Symbol::read(row),
                distance: 0,
                step: None,
            });
        }
        Ok(())
    }

    fn follow(
        &mut self,
        db: &Connection,
        project: &[u8],
        deadline: i64,
    ) -> rusqlite::Result<()> {
        let mut statement = db.prepare(
            "SELECT n.id,n.name,n.qualified_name,n.file_path,n.start_line,\
             e.id,e.type FROM edges e JOIN nodes n ON n.id=e.source_id \
             WHERE e.project=?1 AND n.project=?1 AND e.target_id=?2 \
             AND e.type IN ('CALLS','IMPORTS') ORDER BY e.id LIMIT 3001",
        )?;
        let mut edges = 0;
        let mut head = 0;
        while head < self.visits.len() {
            if now() >= deadline {
                self.capped = true;
                break;
            }
            let distance = self.visits[head].distance;
            let id = self.visits[head].symbol.id;
            let mut rows = statement.query(params![sql_text(project), id])?;
            while let Some(row) = rows.next()? {
                edges += 1;
                if edges > EDGES {
                    self.capped = true;
                    return Ok(());
                }
                let id = int(row, 0);
                if self.visits.iter().any(|visit| visit.symbol.id == id) {
                    continue;
                }
                if self.visits.len() == VISITS || distance >= DEPTH {
                    self.capped = true;
                    continue;
                }
                self.visits.push(Visit {
                    symbol: Symbol::read(row),
                    distance: distance + 1,
                    step: Some(Step {
                        parent: head,
                        edge_id: int(row, 5),
                        kind: Text::cut(column(row, 6).unwrap_or_default(), 23),
                    }),
                });
            }
            head += 1;
        }
        Ok(())
    }

    fn finding<'a>(&'a self, visit: &'a Visit) -> Finding<'a> {
        let mut path = Vec::new();
        let mut from = visit;
        while let Some(step) = &from.step {
            let to = &self.visits[step.parent];
            path.push(PathEdge {
                edge_id: step.edge_id,
                kind: &step.kind,
                from: &from.symbol,
                to: &to.symbol,
            });
            from = to;
        }
        Finding {
            symbol: &visit.symbol,
            distance: visit.distance,
            test_candidate: is_test_file(&visit.symbol.file_path),
            path,
        }
    }

    /// The nearest dependents come first. The counts cover all of them, also
    /// when the list is cut.
    fn structural(&self) -> Structural<'_> {
        let dependents = &self.visits[self.seeds..];
        Structural {
            findings: dependents
                .iter()
                .take(SHOWN)
                .map(|visit| self.finding(visit))
                .collect(),
            basis: "CALLS and IMPORTS; reverse dependency paths",
            max_depth: DEPTH,
            visit_cap: VISITS,
            result_cap: SHOWN,
            available: !self.failed && self.seeds > 0,
            seed_count: self.seeds,
            reachable: dependents.len(),
            direct: dependents
                .iter()
                .filter(|visit| visit.distance == 1)
                .count(),
            test_candidates: dependents
                .iter()
                .filter(|visit| is_test_file(&visit.symbol.file_path))
                .count(),
            truncated: self.capped || dependents.len() > SHOWN,
            error: if self.failed {
                Some("Graph query failed or exceeded its time bound.")
            } else if self.seeds == 0 {
                Some("Selection is absent from this index snapshot.")
            } else {
                None
            },
        }
    }
}

/// A private directory for one git child's output. Dropping it removes both.
struct OutputDir {
    dir: CString,
    log: CString,
}

impl OutputDir {
    fn new() -> Option<Self> {
        // The Windows version writes a longer path back into the buffer.
        let mut dir = [0u8; 256];
        let template = b"/tmp/cbm-impact-XXXXXX";
        dir[..template.len()].copy_from_slice(template);
        ffi_output::bytes(&dir);
        // SAFETY: the buffer is writable, terminated, and has the 256 bytes
        // the Windows version asks for.
        if unsafe { cbm_mkdtemp(dir.as_mut_ptr().cast()) }.is_null() {
            return None;
        }
        let dir = CStr::from_bytes_until_nul(&dir).ok()?.to_owned();
        let log = CString::new([dir.to_bytes(), b"/output"].concat()).ok()?;
        Some(Self { dir, log })
    }

    fn log_path(&self) -> Option<&Path> {
        cache_path(&self.log)
    }

    fn too_large(&self) -> bool {
        self.log_path()
            .and_then(|log| fs::metadata(log).ok())
            .is_some_and(|log| log.len() > OUTPUT_CAP)
    }

    /// Remove the output. False when it is still there.
    fn remove_log(&self) -> bool {
        self.log_path()
            .is_some_and(|log| match fs::remove_file(log) {
                Ok(()) => true,
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            })
    }
}

impl Drop for OutputDir {
    fn drop(&mut self) {
        self.remove_log();
        if let Some(dir) = cache_path(&self.dir) {
            let _ = fs::remove_dir(dir);
        }
    }
}

/// One supervised child. Its poll loop ends before the handle drops.
struct Process(*mut c_void);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle.
        unsafe { cbm_subprocess_destroy(self.0) };
    }
}

#[cfg(unix)]
fn git_program() -> Option<CString> {
    Some(c"git".into())
}

/// `CreateProcess` does not look a bare name up in PATH.
#[cfg(windows)]
fn git_program() -> Option<CString> {
    // SAFETY: the result is NULL or a C string valid until the next lookup
    // on this thread, and this copies it.
    let path = unsafe { c_bytes(cbm_find_cli(c"git".as_ptr(), ptr::null())) }?;
    (!path.is_empty() && path.len() < 1024)
        .then(|| CString::new(path).ok())
        .flatten()
}

fn pointers(strings: &[&CStr]) -> Vec<*const c_char> {
    let pointers: Vec<_> = strings
        .iter()
        .map(|text| ffi_output::c_str(text))
        .chain([ptr::null()])
        .collect();
    ffi_output::rows(&pointers);
    pointers
}

/// The git reads of one analysis, which share a deadline.
struct Git<'a> {
    root: &'a CStr,
    deadline: i64,
    /// Cancellation, the deadline or the output cap stopped a read.
    bounded: bool,
}

impl Git<'_> {
    fn stopped(&self) -> bool {
        CANCELLED.load(Ordering::SeqCst) || now() >= self.deadline
    }

    /// The whole output of `git <args>`, or `None` when it did not end
    /// cleanly. The supervisor writes it to a file, because a line callback
    /// cannot carry a path with a newline.
    fn read(&mut self, args: &[&CStr]) -> Option<Vec<u8>> {
        if self.stopped() {
            self.bounded = true;
            return None;
        }
        let git = git_program()?;
        let output = OutputDir::new()?;
        let mut argv: Vec<&CStr> = vec![
            &git,
            c"--no-optional-locks",
            c"-c",
            c"protocol.allow=never",
            c"-c",
            c"core.fsmonitor=false",
            c"-c",
            c"core.untrackedCache=false",
            c"-C",
            self.root,
        ];
        argv.extend(args);
        let argv = pointers(&argv);
        // Git before 2.44 rejects --no-lazy-fetch, but not its variable. The
        // empty list denies every transport a repository could configure.
        let env = pointers(&[
            c"GIT_NO_LAZY_FETCH=1",
            c"GIT_ALLOW_PROTOCOL=",
            c"GIT_TERMINAL_PROMPT=0",
        ]);
        let options = ProcessOptions {
            bin: argv[0],
            argv: argv.as_ptr(),
            env_overrides: env.as_ptr(),
            windows_cmd_payload: ptr::null(),
            log_file: ffi_output::c_str(&output.log),
            on_log_line: None,
            log_context: ptr::null_mut(),
            quiet_timeout_ms: 2000,
            cancel_grace_ms: 100,
            memory_limit_bytes: 0,
            delete_log_on_exit: false,
            strip_git_repo_env: true,
            stdout_file: ptr::null(),
            stdin_file: ptr::null(),
            strings: PhantomData,
        };
        let mut handle = ptr::null_mut();
        let mut result = ProcessResult::default();
        // SAFETY: the options and the strings they point at outlive the
        // child. The guard owns the handle once spawn succeeds.
        unsafe {
            ffi_output::written(&raw const options, 1);
            ffi_output::written(&raw const result, 1);
            if cbm_subprocess_spawn(&options, &mut handle) != 0 {
                return None;
            }
        }
        let process = Process(handle);
        let poll = loop {
            // SAFETY: the guard keeps the handle live.
            let poll = unsafe { cbm_subprocess_poll(process.0, &mut result) };
            if poll != POLL_RUNNING {
                break poll;
            }
            if self.stopped() || output.too_large() {
                self.bounded = true;
                // SAFETY: as above. Asking again is harmless.
                unsafe { cbm_subprocess_request_cancel(process.0) };
            }
            thread::sleep(Duration::from_millis(10));
        };
        if poll != POLL_TERMINAL
            || result.outcome != PROCESS_CLEAN
            || result.cancellation_requested
            || result.supervision_failed
        {
            return None;
        }
        if output.too_large() {
            self.bounded = true;
            return None;
        }
        let bytes = fs::read(output.log_path()?).ok()?;
        drop(process);
        output.remove_log().then_some(bytes)
    }
}

fn is_hash(text: &[u8]) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Serialize)]
struct CommitJson {
    hash: Text,
    subject: Text,
    time: i64,
    files: usize,
}

#[derive(Serialize)]
struct Cochange {
    file_path: Text,
    shared_commits: usize,
    commit_refs: Vec<Text>,
}

#[derive(Default, Serialize)]
struct History {
    commits: Vec<CommitJson>,
    cochanges: Vec<Cochange>,
    commit_cap: usize,
    mass_change_threshold: usize,
    window_days: i32,
    meaning: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shallow: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree_status_known: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection_uncommitted: Option<bool>,
    available: bool,
    truncated: bool,
    commits_scanned: usize,
    commits_considered: usize,
    selection_commits: usize,
    merges_excluded: usize,
    mass_changes_excluded: usize,
    read_errors: usize,
    cochanges_omitted: usize,
}

/// NUL-terminated tokens. Bytes after the last NUL are not a token.
struct Tokens<'a>(&'a [u8]);

impl<'a> Iterator for Tokens<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let end = self.0.iter().position(|&byte| byte == 0);
        let (token, rest) = match end {
            Some(end) => (Some(&self.0[..end]), &self.0[end + 1..]),
            None => (None, &b""[..]),
        };
        self.0 = rest;
        token
    }
}

impl History {
    fn read(root: &CStr, file: &CStr, deadline: i64) -> Self {
        let mut history = Self {
            commit_cap: COMMITS,
            mass_change_threshold: MASS_FILES,
            window_days: WINDOW_DAYS,
            meaning: "Co-changes are historical association, not functional \
                      dependencies or defect probabilities.",
            ..Self::default()
        };
        let mut git = Git {
            root,
            deadline,
            bounded: false,
        };
        history.read_repository(&mut git, file);
        history.truncated |= git.bounded;
        history
    }

    fn read_repository(&mut self, git: &mut Git<'_>, file: &CStr) {
        let head = git
            .read(&[c"rev-parse", c"--verify", c"HEAD"])
            .and_then(|head| {
                let end = head
                    .iter()
                    .position(|byte| matches!(byte, b'\r' | b'\n' | 0))
                    .unwrap_or(head.len());
                CString::new(&head[..end]).ok()
            })
            .filter(|head| is_hash(head.to_bytes()));
        let Some(head) = head else {
            self.error =
                Some("No readable committed Git HEAD is available locally.");
            return;
        };
        self.head = Some(Text(head.to_bytes().to_vec()));
        self.shallow = git
            .read(&[c"rev-parse", c"--is-shallow-repository"])
            .map(|answer| answer.starts_with(b"true"));
        self.read_errors += usize::from(self.shallow.is_none());
        self.selection_uncommitted = git
            .read(&[
                c"--literal-pathspecs",
                c"status",
                c"--porcelain=v1",
                c"-z",
                c"--untracked-files=normal",
                c"--",
                file,
            ])
            .map(|status| !status.is_empty());
        self.worktree_status_known = Some(self.selection_uncommitted.is_some());
        let log = git.read(&[
            c"log",
            c"--max-count=201",
            c"--since=548.days",
            c"--format=%x00CBM-COMMIT%x00%H%x00%P%x00%ct%x00%s%x00",
            c"--name-only",
            c"-z",
            c"--no-renames",
            c"--no-ext-diff",
            c"--no-textconv",
            c"--no-show-signature",
            c"--relative",
            &head,
            c"--",
        ]);
        match log {
            Some(log) => self.read_log(&log, file.to_bytes()),
            None => self.read_errors += 1,
        }
    }

    fn read_log(&mut self, log: &[u8], file: &[u8]) {
        let mut tokens = Tokens(log);
        while let Some(token) = tokens.next() {
            if token.is_empty() {
                continue;
            }
            if token != b"CBM-COMMIT" {
                self.read_errors += 1;
                break;
            }
            if self.commits_scanned == COMMITS {
                self.truncated = true;
                break;
            }
            if self.read_commit(&mut tokens, file).is_none() {
                self.read_errors += 1;
                break;
            }
        }
        self.available = self.commits_scanned > 0 && self.read_errors == 0;
        self.cochanges.sort_by(|a, b| {
            b.shared_commits
                .cmp(&a.shared_commits)
                .then_with(|| a.file_path.0.cmp(&b.file_path.0))
        });
        self.cochanges_omitted =
            self.cochanges.len().saturating_sub(SHOWN_COFILES);
        self.cochanges.truncate(SHOWN_COFILES);
    }

    /// Read one commit after its marker. `None` when its header is malformed.
    fn read_commit<'a>(
        &mut self,
        tokens: &mut Tokens<'a>,
        file: &[u8],
    ) -> Option<()> {
        let hash = tokens.next()?;
        let parents = tokens.next()?;
        let epoch = tokens.next()?;
        let subject = tokens.next()?;
        if !is_hash(hash) {
            return None;
        }
        let time = std::str::from_utf8(epoch)
            .ok()?
            .parse()
            .ok()
            .filter(|&time: &i64| time >= 0)?;
        self.commits_scanned += 1;

        // After the header git prints an empty token, then a newline before
        // the first name. Another empty token ends the commit, and no file
        // name is empty.
        if let [0, rest @ ..] = tokens.0 {
            tokens.0 = rest;
        }
        let mut files: Vec<&'a [u8]> = Vec::new();
        let mut first = true;
        while !matches!(tokens.0, [] | [0, ..]) {
            let Some(mut path) = tokens.next() else {
                self.read_errors += 1;
                break;
            };
            if std::mem::take(&mut first) {
                path = path.strip_prefix(b"\n").unwrap_or(path);
            }
            if !path.is_empty() {
                files.push(path);
            }
        }

        if parents.contains(&b' ') {
            self.merges_excluded += 1;
            return Some(());
        }
        if files.len() > MASS_FILES {
            self.mass_changes_excluded += 1;
            return Some(());
        }
        self.commits_considered += 1;
        if !files.contains(&file) {
            return Some(());
        }
        self.selection_commits += 1;
        if self.commits.len() < SHOWN_COMMITS {
            self.commits.push(CommitJson {
                hash: Text(hash.to_vec()),
                subject: Text::cut(subject, 240),
                time,
                files: files.len(),
            });
        }
        for other in files.into_iter().filter(|&other| other != file) {
            self.add_cochange(other, hash);
        }
        Some(())
    }

    fn add_cochange(&mut self, path: &[u8], hash: &[u8]) {
        let known = self
            .cochanges
            .iter()
            .position(|cochange| cochange.file_path.0 == path);
        let index = match known {
            Some(index) => index,
            None if self.cochanges.len() == COFILES => {
                self.truncated = true;
                return;
            }
            None => {
                self.cochanges.push(Cochange {
                    file_path: Text(path.to_vec()),
                    shared_commits: 0,
                    commit_refs: Vec::new(),
                });
                self.cochanges.len() - 1
            }
        };
        let cochange = &mut self.cochanges[index];
        cochange.shared_commits += 1;
        if cochange.commit_refs.len() < COMMIT_REFS {
            cochange.commit_refs.push(Text(hash.to_vec()));
        }
    }
}

#[derive(Serialize)]
struct Coverage {
    kind: Text,
    count: i64,
}

#[derive(Serialize)]
struct Snapshot {
    indexed_at: Text,
    generation: Text,
    index_revision: &'static str,
    freshness: &'static str,
    coverage_recording: Text,
    coverage: Vec<Coverage>,
}

#[derive(Serialize)]
struct Analysis<'a> {
    status: &'static str,
    project: Text,
    file_path: Text,
    scope: &'static str,
    computed_at: i64,
    cache_seconds: i64,
    snapshot: Snapshot,
    structural: Structural<'a>,
    history: History,
}

/// The part of the file to analyze: a node id, a qualified name, or neither
/// for the whole file.
#[derive(Clone, Copy)]
struct Selection<'a> {
    node_id: i64,
    qualified_name: &'a [u8],
}

fn generation(store: Store) -> Text {
    let mut buffer = [0u8; 80];
    // SAFETY: the store is open and the buffer has the given size.
    unsafe {
        cbm_store_generation(
            store.raw(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        );
    }
    let end = buffer.iter().position(|&byte| byte == 0);
    Text(buffer[..end.unwrap_or(buffer.len())].to_vec())
}

/// Whether the index recorded all of its coverage.
fn recording_status(store: Store, project: &CStr) -> Option<Text> {
    let mut meta = CoverageMeta {
        project: ptr::null(),
        generation: ptr::null(),
        index_mode: ptr::null(),
        recorded_at: ptr::null(),
        recording_status: ptr::null(),
        ignored_files_stored: 0,
        ignored_files_total: 0,
        coverage_version: 0,
        hash_records_complete: false,
        unresolved_calls_complete: false,
        indexed_checkout_sha: ptr::null(),
    };
    // SAFETY: the store is open. The reader fills the zeroed row with strings
    // it owns until the clear, and the status is copied before that.
    unsafe {
        ffi_output::written(&raw const meta, 1);
        let status = cbm_store_coverage_meta_get(
            store.raw(),
            ffi_output::c_str(project),
            &mut meta,
        );
        let recording = (status == 0)
            .then(|| c_bytes(meta.recording_status))
            .flatten()
            .map(|status| Text(status.to_vec()));
        cbm_store_coverage_meta_clear(&mut meta);
        recording
    }
}

/// The indexer's own coverage categories. The flag is false when the read
/// did not finish.
fn coverage(
    db: &Connection,
    project: &[u8],
    deadline: i64,
) -> (Vec<Coverage>, bool) {
    let _guard = QueryDeadline::new(db, deadline);
    let mut coverage = Vec::new();
    let mut read = || -> rusqlite::Result<()> {
        let mut statement = db.prepare(
            "SELECT kind,count(*) FROM index_coverage WHERE project=?1 \
             GROUP BY kind ORDER BY kind",
        )?;
        let mut rows = statement.query([sql_text(project)])?;
        while let Some(row) = rows.next()? {
            coverage.push(Coverage {
                kind: Text(column(row, 0).unwrap_or_default().to_vec()),
                count: int(row, 1),
            });
        }
        Ok(())
    };
    let complete = read().is_ok();
    (coverage, complete)
}

fn analysis_json(
    store: Store,
    project: &[u8],
    file: &[u8],
    selection: &Selection<'_>,
) -> Option<Vec<u8>> {
    if !valid_path(file) {
        return None;
    }
    let project_name = CString::new(project).ok()?;
    let file_name = CString::new(file).ok()?;
    let db = store.db()?;
    // One read transaction. Dropping it rolls back.
    let transaction = db.unchecked_transaction().ok()?;
    let (indexed_at, root) = transaction
        .query_row(
            "SELECT indexed_at, root_path FROM projects WHERE name=?1",
            [sql_text(project)],
            |row| {
                let text =
                    |index| column(row, index).unwrap_or_default().to_vec();
                Ok((Text(text(0)), CString::new(text(1)).unwrap_or_default()))
            },
        )
        .ok()?;
    let computed_at = now();
    let generation = generation(store);
    let recording = recording_status(store, &project_name);
    let deadline = now() + SECONDS;
    let (coverage, complete) = coverage(&transaction, project, deadline);
    let snapshot = Snapshot {
        indexed_at,
        generation,
        index_revision: "unknown",
        freshness: "The index does not record a Git revision; equivalence to \
                    HEAD or the worktree is unverified.",
        coverage_recording: recording
            .filter(|_| complete)
            .unwrap_or_else(|| Text(b"unavailable".to_vec())),
        coverage,
    };
    let walk = Walk::run(&transaction, project, file, selection, deadline);
    drop(transaction);
    let whole_file =
        selection.node_id < 0 && selection.qualified_name.is_empty();
    json(&Analysis {
        status: "ready",
        project: Text(project.to_vec()),
        file_path: Text(file.to_vec()),
        scope: if whole_file { "file" } else { "symbol" },
        computed_at,
        cache_seconds: CACHE_SECONDS,
        snapshot,
        structural: walk.structural(),
        history: History::read(&root, &file_name, deadline),
    })
}

/// What one analysis reads. Equal requests share its result.
#[derive(Clone, PartialEq)]
struct Request {
    db_path: CString,
    generation: Text,
    indexed_at: Vec<u8>,
    project: Vec<u8>,
    file: Vec<u8>,
    node_id: i64,
    qualified_name: Vec<u8>,
}

impl Request {
    fn analyze(&self) -> Option<OtherText> {
        let store = QueryStore::open(cache_path(&self.db_path)?)?;
        // SAFETY: the guard keeps the store open through the analysis.
        let borrowed = unsafe { Store::borrow(store.as_ptr()) }?;
        let selection = Selection {
            node_id: self.node_id,
            qualified_name: &self.qualified_name,
        };
        analysis_json(borrowed, &self.project, &self.file, &selection)
            .and_then(|json| OtherText::new(&json))
    }
}

struct Job {
    request: Request,
    worker: Option<JoinHandle<()>>,
    /// Unset while the worker runs.
    result: Option<(i64, OtherText)>,
}

/// The one analysis. Another selection gets `busy` while it runs. Whoever
/// takes a finished job out joins its thread.
static JOB: Mutex<Option<Job>> = Mutex::new(None);

fn job() -> MutexGuard<'static, Option<Job>> {
    JOB.lock().unwrap_or_else(PoisonError::into_inner)
}

fn work(request: &Request) {
    let json = panic::catch_unwind(|| request.analyze())
        .ok()
        .flatten()
        .or_else(|| OtherText::new(UNREADABLE));
    let mut job = job();
    if let Some(job) = &mut *job {
        job.result = json.map(|json| (now(), json));
    }
    // Count this thread's blocks before another thread can free them.
    // SAFETY: this only publishes the calling thread's counters.
    unsafe { cbm_mem_class_flush_thread() };
}

/// Join a finished worker and drop its result.
fn clear(job: &mut Option<Job>) {
    if let Some(worker) = job.take().and_then(|job| job.worker) {
        let _ = worker.join();
    }
}

/// The cached analysis, or the state of the worker that computes it.
pub(super) fn request_json(
    store: Store,
    project: &[u8],
    file: &[u8],
    node_id: i64,
    qualified_name: &[u8],
    refresh: bool,
) -> Option<Vec<u8>> {
    if !valid_path(file) {
        return Some(BAD_PATH.to_vec());
    }
    // SAFETY: the path is NULL or a C string the open store owns.
    let path = unsafe { c_bytes(cbm_store_db_path(store.raw())) };
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return Some(NO_INDEX.to_vec());
    };
    let request = Request {
        db_path: CString::new(path).ok()?,
        generation: generation(store),
        indexed_at: store
            .db()?
            .query_row(
                "SELECT indexed_at FROM projects WHERE name=?1",
                [sql_text(project)],
                |row| Ok(column(row, 0).unwrap_or_default().to_vec()),
            )
            .unwrap_or_default(),
        project: project.to_vec(),
        file: file.to_vec(),
        node_id,
        qualified_name: qualified_name.to_vec(),
    };
    let mut slot = job();
    if let Some(job) = &*slot {
        let same = job.request == request;
        match &job.result {
            None => return Some(if same { PENDING } else { BUSY }.to_vec()),
            Some((completed, json))
                if same && !refresh && now() - completed < CACHE_SECONDS =>
            {
                return Some(json.bytes().to_vec());
            }
            Some(_) => {}
        }
    }
    clear(&mut slot);
    let input = request.clone();
    // The worker stores its result under the lock held here.
    let worker = thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || work(&input));
    let Ok(worker) = worker else {
        return Some(NO_WORKER.to_vec());
    };
    *slot = Some(Job {
        request,
        worker: Some(worker),
        result: None,
    });
    Some(PENDING.to_vec())
}

// For the exported calls, C passes NULL or an open store it keeps on this
// thread, and NULL or live NUL-terminated strings.

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_impact_analysis_json(
    store: *mut c_void,
    project: *const c_char,
    file: *const c_char,
    node_id: i64,
    qualified_name: *const c_char,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        let selection = Selection {
            node_id,
            qualified_name: c_bytes(qualified_name).unwrap_or_default(),
        };
        analysis_json(
            Store::borrow(store)?,
            c_bytes(project)?,
            c_bytes(file)?,
            &selection,
        )
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_impact_analysis_request(
    store: *mut c_void,
    project: *const c_char,
    file: *const c_char,
    node_id: i64,
    qualified_name: *const c_char,
    refresh: bool,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        let (Some(store), Some(project), Some(file)) =
            (Store::borrow(store), c_bytes(project), c_bytes(file))
        else {
            return Some(BAD_PATH.to_vec());
        };
        let name = c_bytes(qualified_name).unwrap_or_default();
        request_json(store, project, file, node_id, name, refresh)
    })
}

/// Stop the git child of a running analysis, and refuse new ones until
/// shutdown.
#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_atlas_impact_analysis_cancel() {
    CANCELLED.store(true, Ordering::SeqCst);
}

#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_atlas_impact_analysis_shutdown() {
    // A running worker needs the lock to store its result.
    let running = match &mut *job() {
        Some(job) if job.result.is_none() => job.worker.take(),
        _ => None,
    };
    if let Some(worker) = running {
        let _ = worker.join();
    }
    let mut job = job();
    clear(&mut job);
    CANCELLED.store(false, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_relative_paths_inside_the_repository_are_valid() {
        for path in ["a", "a/b.c", "a..b", "..a/b", "a/...", " "] {
            assert!(valid_path(path.as_bytes()), "{path:?}");
        }
        for path in [
            "", "/a", "\\a", "a\\b", "c:a", "..", "../a", "a/..", "a/../b",
            "a\nb",
        ] {
            assert!(!valid_path(path.as_bytes()), "{path:?}");
        }
        assert!(valid_path(&[b'a'; 1023]));
        assert!(!valid_path(&[b'a'; 1024]));
    }

    fn log_entry(parents: &str, epoch: &str, files: &[&str]) -> String {
        let hash = "a".repeat(40);
        let mut entry =
            format!("\0CBM-COMMIT\0{hash}\0{parents}\0{epoch}\0subject\0\0\n");
        for file in files {
            entry.push_str(file);
            entry.push('\0');
        }
        entry
    }

    fn read(log: &str) -> History {
        let mut history = History::default();
        history.read_log(log.as_bytes(), b"a");
        history
    }

    #[test]
    fn a_log_yields_commits_and_cochanges() {
        let many: Vec<_> = (0..31).map(|index| format!("f{index}")).collect();
        let many: Vec<_> = many.iter().map(String::as_str).collect();
        let log = [
            log_entry("p", "5", &["a", "z", "new\nline"]),
            log_entry("p q", "4", &["a"]),
            log_entry("p", "3", &many),
            log_entry("", "2", &["z", "a"]),
            log_entry("p", "1", &["z"]),
        ]
        .concat();
        let history = read(&log);
        assert!(history.available);
        assert_eq!(history.commits_scanned, 5);
        assert_eq!(history.commits_considered, 3);
        assert_eq!(history.selection_commits, 2);
        assert_eq!(history.merges_excluded, 1);
        assert_eq!(history.mass_changes_excluded, 1);
        let shared: Vec<_> = history
            .cochanges
            .iter()
            .map(|other| (&*other.file_path.0, other.shared_commits))
            .collect();
        assert_eq!(shared, [(&b"z"[..], 2), (b"new\nline", 1)]);
    }

    #[test]
    fn a_malformed_log_is_unavailable() {
        for log in [
            "garbage\0".into(),
            "\0CBM-COMMIT\0abc\0\x001\0s\0".into(),
            log_entry("p", "", &["a"]),
            log_entry("p", "-1", &["a"]),
            log_entry("p", "1x", &["a"]),
            log_entry("p", "1", &["a"]) + "cut",
        ] {
            let history = read(&log);
            assert!(!history.available, "{log:?}");
            assert_eq!(history.read_errors, 1, "{log:?}");
        }
        assert_eq!(read("").read_errors, 0);
    }
}
