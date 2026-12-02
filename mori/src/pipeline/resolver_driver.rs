//! Coordinate resolve workers and deterministic merge of their edge buffers.

use std::ffi::{c_char, c_int};

#[repr(C)]
struct ResolverRun {
    _opaque: [u8; 0],
}

type Check = unsafe extern "C" fn(*const ResolverRun) -> bool;
type Step = unsafe extern "C" fn(*mut ResolverRun);

#[repr(C)]
struct Ops {
    not_found: c_int,
    abort_preserve_db: c_int,
    missing_required_definitions: unsafe extern "C" fn(*mut ResolverRun) -> bool,
    prepare: unsafe extern "C" fn(*mut ResolverRun) -> bool,
    dispatch: Step,
    begin_merge: Step,
    merge_worker: unsafe extern "C" fn(*mut ResolverRun, c_int, bool) -> bool,
    finish_merge: Step,
    declarations_failed: Check,
    log_failure: unsafe extern "C" fn(bool),
    serial_overrides: Step,
    cancelled: Check,
    summarize: unsafe extern "C" fn(*const ResolverRun),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_resolver_run(
    run: *mut ResolverRun,
    ops: *const Ops,
    file_count: c_int,
    worker_count: c_int,
) -> c_int {
    if file_count == 0 {
        return 0;
    }

    // SAFETY: C lends the context and callback table for the entire call.
    // Dispatch joins every worker before the serial merge reads its results.
    unsafe {
        let ops = &*ops;
        if (ops.missing_required_definitions)(run) {
            return ops.abort_preserve_db;
        }
        if file_count < 0
            || file_count as usize > usize::MAX / size_of::<*const c_char>()
        {
            return ops.not_found;
        }
        if !(ops.prepare)(run) {
            return ops.not_found;
        }

        (ops.dispatch)(run);
        (ops.begin_merge)(run);
        let mut merge_failed = false;
        for worker in 0..worker_count {
            if !(ops.merge_worker)(run, worker, !merge_failed) {
                merge_failed = true;
            }
        }
        (ops.finish_merge)(run);

        let declarations_failed = (ops.declarations_failed)(run);
        if declarations_failed || merge_failed {
            (ops.log_failure)(declarations_failed);
            return ops.abort_preserve_db;
        }
        (ops.serial_overrides)(run);
        if (ops.cancelled)(run) {
            return ops.not_found;
        }
        (ops.summarize)(run);
        0
    }
}
