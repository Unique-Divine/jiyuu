//! The async interface lends its result up to destroy. Synchronous callers
//! take ownership of the response allocation.
use super::*;

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_index_worker_now_ms() -> u64 {
    now()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_index_worker_start_with_policy_log(
    args: Text,
    budget: usize,
    policy: Option<&Policy>,
    single: bool,
    marker: Text,
    quarantine: Text,
    callback: Callback,
    context: Handle,
    origin: u64,
    out: *mut *mut Worker,
) -> i32 {
    SPAWNS.fetch_add(1, Ordering::Relaxed);
    if single {
        SINGLE.fetch_add(1, Ordering::Relaxed);
    }
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller lends terminated strings through spawn and one writable output.
    unsafe {
        crate::ffi_output::write(out, null_mut());
        let Some(args) = optional(args).filter(|a| !a.is_empty()) else {
            return -1;
        };
        let options = Start {
            budget,
            policy: policy.copied().unwrap_or_default(),
            single,
            marker: optional(marker),
            quarantine: optional(quarantine),
            callback,
            context,
            origin,
        };
        let Some(worker) = Worker::start(args, options) else {
            return -1;
        };
        crate::ffi_output::write(out, Box::into_raw(worker));
    }
    0
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_index_worker_poll(
    worker: Option<&Worker>,
    out: *mut *const WorkerResult,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The worker's terminal result remains valid until destroy.
    unsafe {
        crate::ffi_output::write(out, null());
        match worker.ok_or(()).and_then(Worker::poll) {
            Ok(Some(r)) => {
                crate::ffi_output::write(out, lend(r));
                1
            }
            Ok(None) => 0,
            Err(()) => -1,
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_index_worker_request_cancel(
    worker: Option<&Worker>,
) -> bool {
    worker.is_some_and(Worker::cancel)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_response_path(worker: Option<&Worker>) -> Text {
    worker.map_or(null(), |w| c_str(&w.files.response))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_index_worker_log_path(
    worker: Option<&Worker>,
) -> Text {
    worker.map_or(null(), |w| c_str(&w.files.log))
}
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_index_worker_publish_fence_path_for_testing(
    worker: Option<&Worker>,
) -> Text {
    worker.and_then(|w| w.files.fence()).map_or(null(), c_str)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_index_worker_destroy(worker: *mut Worker) {
    if worker.is_null() {
        return;
    }
    // SAFETY: The sole owner relinquishes a valid worker only once it is terminal.
    if unsafe { (*worker).result.get().is_none() } {
        log!(
            3,
            c"index.supervisor.destroy_running",
            c"action",
            c"ignored"
        );
        return;
    }
    // SAFETY: Start transferred ownership with Box::into_raw.
    unsafe {
        drop(Box::from_raw(worker));
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_index_spawn_worker_with_policy_log_cancel(
    args: Text,
    policy: Option<&Policy>,
    single: bool,
    marker: Text,
    quarantine: Text,
    callback: Callback,
    context: Handle,
    cancel: Option<&AtomicI32>,
    origin: u64,
    out: *mut WorkerResult,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    let mut worker = null_mut();
    // SAFETY: Inputs live through the synchronous call. The result slot is writable.
    unsafe {
        out.write(WorkerResult::default());
        written(out, 1);
        if cbm_index_worker_start_with_policy_log(
            args,
            0,
            policy,
            single,
            marker,
            quarantine,
            callback,
            context,
            origin,
            &mut worker,
        ) != 0
        {
            return -1;
        }
    }
    // SAFETY: This wrapper owns the newly started worker.
    let mut worker = unsafe { Box::from_raw(worker) };
    let mut forwarded = false;
    loop {
        if !forwarded && cancel.is_some_and(|c| c.load(Ordering::Acquire) != 0) {
            forwarded = worker.cancel();
        }
        match worker.poll() {
            Ok(Some(_)) => break,
            Err(()) => {
                worker.cancel();
            }
            _ => {}
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let Some(result) = worker.result.take() else {
        return -1;
    };
    // SAFETY: The result and its response allocation transfer to the caller.
    unsafe {
        out.write(result);
        written(out, 1);
    }
    0
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_index_worker_result_free(
    result: Option<&mut WorkerResult>,
) {
    if let Some(r) = result {
        // SAFETY: Synchronous results own a nullable malloc buffer.
        unsafe {
            libc::free(r.response.cast());
            r.response = null_mut();
            written(r, 1);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_worker_start(
    args: Text,
    budget: usize,
    single: bool,
    marker: Text,
    quarantine: Text,
    out: *mut *mut Worker,
) -> i32 {
    // SAFETY: This entry point forwards the same borrowed arguments and output slot.
    unsafe {
        cbm_index_worker_start_with_policy_log(
            args,
            budget,
            None,
            single,
            marker,
            quarantine,
            None,
            null_mut(),
            0,
            out,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_worker_start_with_log(
    args: Text,
    budget: usize,
    single: bool,
    marker: Text,
    quarantine: Text,
    callback: Callback,
    context: Handle,
    out: *mut *mut Worker,
) -> i32 {
    // SAFETY: This entry point forwards the same borrowed arguments and output slot.
    unsafe {
        cbm_index_worker_start_with_policy_log(
            args, budget, None, single, marker, quarantine, callback, context,
            0, out,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_worker_start_with_policy(
    args: Text,
    budget: usize,
    policy: Option<&Policy>,
    single: bool,
    marker: Text,
    quarantine: Text,
    origin: u64,
    out: *mut *mut Worker,
) -> i32 {
    // SAFETY: This entry point forwards the same borrowed arguments and output slot.
    unsafe {
        cbm_index_worker_start_with_policy_log(
            args,
            budget,
            policy,
            single,
            marker,
            quarantine,
            None,
            null_mut(),
            origin,
            out,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_spawn_worker(
    args: Text,
    single: bool,
    marker: Text,
    quarantine: Text,
    out: *mut WorkerResult,
) -> i32 {
    // SAFETY: This entry point forwards the same borrowed arguments and output slot.
    unsafe {
        cbm_index_spawn_worker_with_policy_log_cancel(
            args,
            None,
            single,
            marker,
            quarantine,
            None,
            null_mut(),
            None,
            0,
            out,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_spawn_worker_with_log(
    args: Text,
    single: bool,
    marker: Text,
    quarantine: Text,
    callback: Callback,
    context: Handle,
    out: *mut WorkerResult,
) -> i32 {
    // SAFETY: This entry point forwards the same borrowed arguments and output slot.
    unsafe {
        cbm_index_spawn_worker_with_policy_log_cancel(
            args, None, single, marker, quarantine, callback, context, None, 0,
            out,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_index_spawn_worker_with_log_cancel(
    args: Text,
    single: bool,
    marker: Text,
    quarantine: Text,
    callback: Callback,
    context: Handle,
    cancel: Option<&AtomicI32>,
    out: *mut WorkerResult,
) -> i32 {
    // SAFETY: This entry point forwards the same borrowed arguments and output slot.
    unsafe {
        cbm_index_spawn_worker_with_policy_log_cancel(
            args, None, single, marker, quarantine, callback, context, cancel,
            0, out,
        )
    }
}
