//! Own an exec-based worker until both process and progress log have drained.
//! The polling thread owns the result. Cancellation shares only the process
//! handle and the atomic supervision state.
use super::{
    Disposition, FenceClaim, LimitAction, Supervision, TerminalFacts,
    WorkerPublication, response_disposition, worker_publication,
};
use crate::child_process::native::{ProcessOptions, ProcessResult};
use crate::ffi_output::{c_str, lend, rows, written};
use crate::request::optional;
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::ptr::{null, null_mut};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicI32, Ordering},
};
type Text = *const c_char;
type Handle = *mut c_void;
type Callback = Option<unsafe extern "C" fn(Text, Handle)>;

macro_rules! log{
 ($level:expr,$msg:expr,$($field:expr),+ $(,)?)=>{{
 let fields=[$(c_str($field)),+];
 // SAFETY: Each invocation supplies pairs of terminated strings and a null sentinel.
 unsafe{
 match fields.as_slice(){
 [a,b]=>cbm_log($level,c_str($msg),*a,*b,null::<c_char>()),
 [a,b,c,d]=>cbm_log($level,c_str($msg),*a,*b,*c,*d,null::<c_char>()),
 [a,b,c,d,e,f]=>cbm_log($level,c_str($msg),*a,*b,*c,*d,*e,*f,null::<c_char>()),
 [a,b,c,d,e,f,g,h,i,j]=>cbm_log($level,c_str($msg),*a,*b,*c,*d,*e,*f,*g,*h,*i,*j,null::<c_char>()),
 _=>unreachable!(),
 }
 }
 }}
}
mod arguments;
mod files;
pub(crate) mod native;
pub(crate) mod resources;
pub(crate) mod role;
use files::{Artifacts, claim};
use resources::{Limits, now};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_log(level: i32, msg: Text, ...);
    fn cbm_safe_getenv(
        name: Text,
        buf: *mut c_char,
        n: usize,
        fallback: Text,
    ) -> Text;
    fn cbm_env_long(name: Text, out: *mut c_long) -> bool;
    fn cbm_http_server_resolve_binary_path(
        hint: Text,
        buf: *mut c_char,
        n: usize,
    ) -> bool;
    fn cbm_subprocess_spawn(
        opts: *const ProcessOptions,
        out: *mut Handle,
    ) -> i32;
    fn cbm_subprocess_request_cancel(process: Handle) -> bool;
    fn cbm_subprocess_destroy(process: Handle);
    fn cbm_subprocess_poll(process: Handle, result: *mut ProcessResult) -> i32;
    fn cbm_subprocess_root_running(process: Handle) -> bool;
    fn cbm_proc_outcome_str(outcome: i32) -> Text;
    static cbm_profile_active: bool;
}

fn number(n: impl ToString) -> CString {
    CString::new(n.to_string()).unwrap_or_default()
}
fn nonempty(s: &CStr) -> Text {
    if s.is_empty() { null() } else { c_str(s) }
}
fn env<const N: usize>(key: &CStr) -> Option<CString> {
    let mut buf = [0; N];
    // SAFETY: The native resolver writes a terminated value within the given capacity.
    unsafe {
        optional(cbm_safe_getenv(c_str(key), buf.as_mut_ptr(), N, null()))
            .map(CStr::to_owned)
    }
}
fn timeout() -> i32 {
    let key = c"CBM_INDEX_WORKER_TIMEOUT_S";
    let mut seconds = 0;
    // SAFETY: The resolver borrows a static name and writes one long.
    if unsafe { cbm_env_long(c_str(key), &mut seconds) }
        && seconds > 0
        && seconds <= c_long::from(i32::MAX / 1000)
    {
        return seconds as i32 * 1000;
    }
    if let Some(v) = env::<32>(key).filter(|s| !s.is_empty()) {
        log!(
            2,
            c"index.supervisor.worker_timeout_ignored",
            c"value",
            &v,
            c"action",
            c"using_default"
        );
    }
    900_000
}

#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_job_memory_limit(bytes: usize) -> usize {
    if bytes < 512 * 1024 * 1024 {
        0
    } else {
        bytes.saturating_add(bytes / 2)
    }
}

static SPAWNS: AtomicI32 = AtomicI32::new(0);
static SINGLE: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
extern "C" fn cbm_index_supervisor_spawn_count() -> i32 {
    SPAWNS.load(Ordering::Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn cbm_index_supervisor_spawn_st_count() -> i32 {
    SINGLE.load(Ordering::Relaxed)
}

pub(crate) struct Worker {
    process: Handle,
    files: Artifacts,
    supervision: Supervision,
    progress: Mutex<Progress>,
    result: OnceLock<WorkerResult>,
}

struct Progress {
    callback: Callback,
    context: Handle,
    offset: c_long,
    limits: Limits,
    terminal: Option<ProcessResult>,
    result: WorkerResult,
}

impl Default for WorkerResult {
    fn default() -> Self {
        // SAFETY: All fields are integers, flags, arrays or a nullable buffer.
        let mut result: Self = unsafe { std::mem::zeroed() };
        result.outcome = 5;
        result.exit_code = -1;
        result
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // SAFETY: The caller relinquishes its handle after polling and cancellation stop.
        unsafe {
            cbm_subprocess_destroy(self.process);
            if let Some(result) = self.result.get() {
                libc::free(result.response.cast());
            }
        }
    }
}

impl Worker {
    fn start(args: &CStr, options: Start<'_>) -> Option<Box<Self>> {
        if role::cbm_index_supervisor_should_wrap()
            && env::<32>(c"CBM_INDEX_SUPERVISOR").as_deref() == Some(c"0")
        {
            log!(
                3,
                c"index.supervisor.disable_refused",
                c"action",
                c"fail_closed"
            );
            return None;
        }
        let build = role::build();
        if build.is_empty() {
            log!(
                3,
                c"index.supervisor.build_fingerprint_unavailable",
                c"action",
                c"refuse_spawn"
            );
            return None;
        }
        let mut path = [0; 4096];
        // SAFETY: The resolver writes a terminated executable path within the buffer.
        if !unsafe {
            cbm_http_server_resolve_binary_path(
                null(),
                path.as_mut_ptr(),
                path.len(),
            )
        } || path[0] == 0
        {
            log!(
                3,
                c"index.supervisor.no_self_path",
                c"action",
                c"fail_closed"
            );
            return None;
        }
        let policy = options.policy;
        let files =
            Artifacts::create(policy.0[2].enabled || policy.0[3].enabled)?;
        // SAFETY: The successful resolver returned a terminated path.
        let bin = unsafe { CStr::from_ptr(path.as_ptr()) };
        let mut argv = vec![
            bin,
            c"cli",
            c"--index-worker",
            arguments::BUILD,
            &build,
            c"index_repository",
            args,
            c"--response-out",
            &files.response,
        ];
        let budget = number(options.budget);
        if options.budget > 0 {
            argv.extend([arguments::BUDGET, budget.as_c_str()]);
        }
        if options.single {
            argv.push(arguments::SINGLE);
        }
        for (key, value) in [
            (arguments::MARKER, options.marker),
            (arguments::QUARANTINE, options.quarantine),
            (arguments::FENCE, files.fence()),
        ] {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                argv.extend([key, value]);
            }
        }
        // libtest owns main in the linked test binary. Pass the original
        // command intact to its worker probe after the option terminator.
        #[cfg(all(test, unix, feature = "c-backend"))]
        if args.to_bytes().starts_with(br#"{"__cbm_test_worker":"#)
            || std::env::var_os("MORI_TOOL_TEST_DIR").is_some()
        {
            argv.splice(
                0..0,
                [
                    bin,
                    c"--ignored",
                    c"--exact",
                    c"--nocapture",
                    c"index_supervision::worker::role::supervisor_test::probe",
                    c"--",
                ],
            );
        }
        let argv = argv
            .into_iter()
            .map(c_str)
            .chain([null()])
            .collect::<Vec<_>>();
        rows(&argv);
        let opts = ProcessOptions {
            bin: c_str(bin),
            argv: argv.as_ptr(),
            log_file: c_str(&files.log),
            quiet_timeout_ms: timeout(),
            memory_limit_bytes: cbm_index_worker_job_memory_limit(
                options.budget,
            ),
            ..Default::default()
        };
        let mut process = null_mut();
        // SAFETY: Spawn consumes all options synchronously and returns an owned handle.
        if unsafe { cbm_subprocess_spawn(lend(&opts), &mut process) } != 0 {
            files.cleanup();
            log!(
                3,
                c"index.supervisor.spawn_failed",
                c"action",
                c"fail_closed"
            );
            return None;
        }
        let progress = Progress {
            callback: options.callback,
            context: options.context,
            offset: 0,
            limits: Limits::new(policy, options.origin),
            terminal: None,
            result: WorkerResult::default(),
        };
        Some(Box::new(Self {
            process,
            files,
            supervision: Supervision::default(),
            progress: Mutex::new(progress),
            result: OnceLock::new(),
        }))
    }

    fn stop(&self) -> bool {
        // SAFETY: The subprocess allows concurrent cancellation until destruction.
        unsafe { cbm_subprocess_request_cancel(self.process) }
    }
    fn cancel(&self) -> bool {
        self.result.get().is_none() && self.supervision.cancel(|| self.stop())
    }

    fn poll(&self) -> Result<Option<&WorkerResult>, ()> {
        if let Some(r) = self.result.get() {
            return Ok(Some(r));
        }
        let mut state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = self.result.get() {
            return Ok(Some(r));
        }
        let state = &mut *state;
        let mut status = 1;
        let mut failed = false;
        if state.terminal.is_none() {
            failed = state.limits.check(self, &mut state.result);
            let mut result = ProcessResult::default();
            // SAFETY: This lock serializes polling and the worker owns its process.
            status = unsafe { cbm_subprocess_poll(self.process, &mut result) };
            if status == 1 {
                state.terminal = Some(result);
            }
        }
        let caught_up = state.callback.is_none_or(|callback| {
            self.files.relay(&mut state.offset, callback, state.context)
        });
        if status == 0 {
            // SAFETY: The root is queried only while polling reports running.
            if failed && unsafe { cbm_subprocess_root_running(self.process) } {
                state.limits.unmeasured(self, &mut state.result);
            }
            return Ok(None);
        }
        let process = state.terminal.as_ref().ok_or(())?;
        if !caught_up {
            return Ok(None);
        }
        let r = &mut state.result;
        r.outcome = process.outcome;
        r.exit_code = process.exit_code;
        r.term_signal = process.term_signal;
        r.forced = process.forced;
        r.tree_quiesced = process.tree_quiesced;
        r.supervision_failed = process.supervision_failed;
        let facts = TerminalFacts {
            clean: r.outcome == 0,
            cancellation_requested: process.cancellation_requested,
            tree_quiesced: r.tree_quiesced,
            supervision_failed: r.supervision_failed,
            resource_violation: r.violation.resource != 0,
            resource_probe_failed: r.resource_probe_failed,
        };
        let decision = self.supervision.terminal(
            facts,
            self.files.fence().map(|path| move || claim(path, &mut 0)),
        );
        r.cancellation_requested = decision.cancellation_requested;
        r.publication_committed = decision.publication_committed;
        if decision.remove_fence {
            self.files.remove_fence();
        }
        let mut disposition = decision.disposition;
        if disposition == Disposition::Clean {
            disposition = response_disposition(self.files.response(r));
        }
        if disposition == Disposition::ResponseRejected {
            r.response_rejected = true;
            r.outcome = 1;
            r.exit_code = -1;
        }
        if disposition == Disposition::ResponseMissing {
            r.response_missing = true;
            self.files.last_phase(r);
        }
        self.files.finish(disposition, r, process);
        Ok(Some(self.result.get_or_init(|| std::mem::take(r))))
    }
}

struct Start<'a> {
    budget: usize,
    policy: Policy,
    single: bool,
    marker: Option<&'a CStr>,
    quarantine: Option<&'a CStr>,
    callback: Callback,
    context: Handle,
    origin: u64,
}
/// Whether one resource has a limit, and which.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Limit {
    pub(crate) enabled: bool,
    pub(crate) value: u64,
}

/// `cbm_index_resource_policy_t`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Policy(pub(crate) [Limit; 4]);

/// `cbm_index_resource_violation_t`. Resource 0 is none.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Violation {
    pub(crate) resource: c_int,
    pub(crate) observed: u64,
    pub(crate) limit: u64,
}

/// `cbm_index_worker_result_t`.
#[repr(C)]
#[derive(Clone)]
pub(crate) struct WorkerResult {
    pub(crate) outcome: c_int,
    pub(crate) exit_code: c_int,
    pub(crate) term_signal: c_int,
    pub(crate) cancellation_requested: bool,
    pub(crate) forced: bool,
    pub(crate) tree_quiesced: bool,
    pub(crate) supervision_failed: bool,
    pub(crate) response_missing: bool,
    pub(crate) last_phase: [c_char; 128],
    pub(crate) worker_log: [c_char; 4096],
    pub(crate) response_rejected: bool,
    pub(crate) violation: Violation,
    pub(crate) resource_probe_failed: bool,
    pub(crate) publication_committed: bool,
    pub(crate) response: *mut c_char,
}
