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

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MergeTrace {
        calls: Vec<(c_int, bool)>,
        released: bool,
        declaration_failed: bool,
        reported: Option<bool>,
        serial_tail_ran: bool,
    }

    unsafe extern "C" fn prepare(_: *mut ResolverRun) -> bool {
        true
    }

    unsafe extern "C" fn skip(_: *mut ResolverRun) -> bool {
        false
    }

    unsafe extern "C" fn idle(_: *mut ResolverRun) {}

    unsafe extern "C" fn merge(
        run: *mut ResolverRun,
        index: c_int,
        enabled: bool,
    ) -> bool {
        // SAFETY: this test lends one live trace for the synchronous callback.
        unsafe { (*run.cast::<MergeTrace>()).calls.push((index, enabled)) };
        index != 0
    }

    unsafe extern "C" fn finish(run: *mut ResolverRun) {
        // SAFETY: this test lends one live trace for the synchronous callback.
        unsafe { (*run.cast::<MergeTrace>()).released = true };
    }

    unsafe extern "C" fn declarations_failed(run: *const ResolverRun) -> bool {
        // SAFETY: the same trace remains live until the driver returns.
        unsafe { (*run.cast::<MergeTrace>()).declaration_failed }
    }

    thread_local! {
        static REPORTED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    unsafe extern "C" fn log_failure(declarations_failed: bool) {
        REPORTED.set(Some(declarations_failed));
    }

    unsafe extern "C" fn tail(run: *mut ResolverRun) {
        // SAFETY: this test lends one live trace for the synchronous callback.
        unsafe { (*run.cast::<MergeTrace>()).serial_tail_ran = true };
    }

    unsafe extern "C" fn cancelled(_: *const ResolverRun) -> bool {
        true
    }

    unsafe extern "C" fn summarize(_: *const ResolverRun) {}

    #[test]
    fn first_failed_merge_disables_later_merges_but_releases_every_buffer() {
        let ops = Ops {
            not_found: -1,
            abort_preserve_db: -2,
            missing_required_definitions: skip,
            prepare,
            dispatch: idle,
            begin_merge: idle,
            merge_worker: merge,
            finish_merge: finish,
            declarations_failed,
            log_failure,
            serial_overrides: tail,
            cancelled,
            summarize,
        };
        for declaration_failed in [false, true] {
            REPORTED.set(None);
            let mut trace = MergeTrace {
                declaration_failed,
                ..MergeTrace::default()
            };
            // SAFETY: all operations borrow trace through the same ABI context.
            let result = unsafe {
                cbm_rust_resolver_run(
                    std::ptr::from_mut(&mut trace).cast(),
                    &ops,
                    8,
                    3,
                )
            };
            trace.reported = REPORTED.get();
            assert_eq!(result, -2);
            assert_eq!(trace.calls, [(0, true), (1, false), (2, false)]);
            assert!(trace.released);
            assert_eq!(trace.reported, Some(declaration_failed));
            assert!(!trace.serial_tail_ran);
        }
    }
}
