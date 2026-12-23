//! What the daemon, the automatic index, the watcher and the C tests call.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{self, AssertUnwindSafe};
use std::ptr;

use super::json::Object;
use super::native::{Host, Level, Policy, WorkerResult, log};
use super::supervise::{self, Disposition, Facts};
use super::{Run, doc_candidates, native, trusted_policy};
use crate::ffi_output;
use crate::project_response::text;
use crate::request::{Arguments, Reply, optional, to_json};

/// `index_doc_candidates_t`.
#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
enum DocCandidates {
    ByMode,
    On,
    Off,
}

/// A panic must not cross into C.
fn guarded(reply: impl FnOnce() -> Option<Reply>) -> *mut c_char {
    panic::catch_unwind(AssertUnwindSafe(reply))
        .ok()
        .flatten()
        .map_or(ptr::null_mut(), Reply::into_raw)
}

/// # Safety
/// `args` is NULL or a terminated string that outlives `'a`.
unsafe fn arguments<'a>(args: *const c_char) -> &'a CStr {
    // SAFETY: The caller lends the string.
    unsafe { optional(args) }.unwrap_or_default()
}

/// # Safety
/// `result` is NULL or a live result.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_supervised_result_disposition(
    spawn_result: c_int,
    result: *const WorkerResult,
) -> Disposition {
    // SAFETY: The caller lends the result.
    supervise::disposition(spawn_result == 0, unsafe { result.as_ref() })
}

/// # Safety
/// `args` is NULL or a terminated string, and `facts` NULL or writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_request_facts_begin(
    args: *const c_char,
    facts: *mut Facts,
) {
    if !facts.is_null() {
        // SAFETY: The caller lends both.
        unsafe { ffi_output::write(facts, Facts::begin(arguments(args))) };
    }
}

/// # Safety
/// Both are NULL or live records of the caller.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_request_facts_record(
    facts: *mut Facts,
    result: *const WorkerResult,
) {
    // SAFETY: The caller lends both.
    if let (Some(facts), Some(result)) =
        unsafe { (facts.as_mut(), result.as_ref()) }
    {
        facts.record(result);
    }
}

/// # Safety
/// `args` is NULL or a terminated string, `result` a live result and `facts`
/// NULL or a live record.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_worker_resource_response(
    args: *const c_char,
    result: *const WorkerResult,
    facts: *const Facts,
) -> *mut c_char {
    // SAFETY: The caller lends all three.
    let (args, result, facts) =
        unsafe { (arguments(args), result.as_ref(), facts.as_ref()) };
    guarded(|| Some(supervise::over_limit(args, result?, facts)))
}

/// # Safety
/// `args` is NULL or a terminated string, and `result` NULL or a live result.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_worker_no_response_failure(
    args: *const c_char,
    result: *const WorkerResult,
) -> *mut c_char {
    // SAFETY: The caller lends both.
    let (args, result) = unsafe { (arguments(args), result.as_ref()) };
    guarded(|| Some(supervise::no_response(args, result)))
}

/// # Safety
/// `args` is NULL or a terminated string, `policy` is writable, and `error`
/// has room for `capacity` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_policy_from_internal_args(
    args: *const c_char,
    policy: *mut Policy,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    // SAFETY: The caller lends the string.
    let args = unsafe { arguments(args) };
    let arguments = Arguments::parse(args).unwrap_or_default();
    match trusted_policy(&arguments) {
        Ok(value) => {
            // SAFETY: The caller lends the record.
            unsafe { ffi_output::write(policy, value) };
            true
        }
        Err(message) => {
            if !error.is_null() && capacity > 0 {
                let message = message.to_bytes();
                let length = message.len().min(capacity - 1);
                // SAFETY: The text and its end fit in the buffer.
                unsafe {
                    ptr::copy_nonoverlapping(
                        message.as_ptr().cast(),
                        error,
                        length,
                    );
                    error.add(length).write(0);
                    ffi_output::written(error, length + 1);
                }
            }
            false
        }
    }
}

/// Index `root` in a worker, without a request. NULL when the settings are not
/// valid.
///
/// # Safety
/// `server` is NULL or live, and `root` NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_run_supervised_path_for_server(
    server: *mut c_void,
    root: *const c_char,
) -> *mut c_char {
    guarded(|| {
        // SAFETY: The caller lends both for the call.
        let (root, host) = unsafe { (optional(root), Host::read(server)) };
        let root = root.filter(|root| !root.is_empty())?;
        let policy = if native::worker_active() {
            trusted_policy(&Arguments::default())
        } else {
            host.configured_policy()
        }
        .inspect_err(|error| {
            log(Level::Error, c"index.policy", &[(c"error", error)]);
        })
        .ok()?;
        let run = Run {
            root: root.to_owned(),
            name: None,
            policy,
            // The worker reads no settings.
            doc_candidates: host.doc_candidates(),
        };
        let mut args = Object::default().with("repo_path", text(root));
        run.put_settings(&mut args)?;
        args.put("_cbm_background", true);
        Some(supervise::run(&host, &to_json(&args)?, &run.policy))
    })
}

/// As above, for the watcher, which has no server.
///
/// # Safety
/// `root` is NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_run_supervised_path(
    root: *const c_char,
) -> *mut c_char {
    // SAFETY: The caller lends the string.
    unsafe {
        cbm_mcp_index_run_supervised_path_for_server(ptr::null_mut(), root)
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_index_restart_cap_for_testing() -> c_int {
    supervise::restart_cap()
}

/// # Safety
/// `server` is NULL or live, and `args` NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_doc_candidates_choice(
    server: *mut c_void,
    args: *const c_char,
) -> DocCandidates {
    // SAFETY: The caller lends both for the call.
    let (host, args) = unsafe { (Host::read(server), arguments(args)) };
    let arguments = Arguments::parse(args).unwrap_or_default();
    match doc_candidates(&host, &arguments) {
        None => DocCandidates::ByMode,
        Some(true) => DocCandidates::On,
        Some(false) => DocCandidates::Off,
    }
}

/// # Safety
/// `pipeline` is live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_index_doc_candidates_apply(
    pipeline: *mut c_void,
    choice: DocCandidates,
) {
    if choice != DocCandidates::ByMode {
        // SAFETY: The caller lends the pipeline.
        unsafe {
            native::cbm_pipeline_set_doc_candidates_enabled(
                pipeline,
                choice == DocCandidates::On,
            );
        }
    }
}

/// # Safety
/// `project` is NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_project_has_committed_index(
    project: *const c_char,
) -> bool {
    // SAFETY: The caller lends the string.
    unsafe { optional(project) }.is_some_and(|project| {
        !project.is_empty() && native::is_servable(project)
    })
}
