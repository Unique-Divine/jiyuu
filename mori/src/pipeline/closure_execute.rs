//! Schedule the stages of a closure repair while C owns its native state.

use std::ffi::c_int;

#[repr(C)]
struct ClosureRun {
    _opaque: [u8; 0],
}

type Check = unsafe extern "C" fn(*mut ClosureRun) -> bool;
type Step = unsafe extern "C" fn(*mut ClosureRun) -> c_int;

#[repr(C)]
struct Ops {
    force_full: c_int,
    abort_preserve: c_int,
    open_stage: Check,
    snapshot_and_purge: Check,
    rehydrate: Check,
    rebuild: Step,
    patch: Check,
    publish: Step,
    finish: unsafe extern "C" fn(*mut ClosureRun, c_int),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_execute(
    run: *mut ClosureRun,
    ops: &Ops,
) -> c_int {
    // SAFETY: C lends the run and its operation table for the duration of this
    // synchronous call. Finish owns cleanup after any attempted stage.
    unsafe {
        let status = (|| {
            if !(ops.open_stage)(run)
                || !(ops.snapshot_and_purge)(run)
                || !(ops.rehydrate)(run)
            {
                return ops.force_full;
            }

            let status = (ops.rebuild)(run);
            if status == ops.abort_preserve {
                return status;
            }
            if status != 0 || !(ops.patch)(run) {
                return ops.force_full;
            }
            (ops.publish)(run)
        })();

        (ops.finish)(run, status);
        status
    }
}

#[repr(C)]
struct RehydrateWorkers {
    _opaque: [u8; 0],
}

type WorkerAction = unsafe extern "C" fn(*mut RehydrateWorkers, c_int);

#[repr(C)]
struct RehydrateOps {
    start: unsafe extern "C" fn(*mut RehydrateWorkers, c_int) -> bool,
    run_inline: WorkerAction,
    join: WorkerAction,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_rehydrate_workers(
    run: *mut RehydrateWorkers,
    ops: &RehydrateOps,
    workers: c_int,
) {
    // SAFETY: C owns the work arguments and keeps all row and arena storage
    // alive until the successful starts are joined.
    unsafe {
        let mut spawned = 0;
        while spawned < workers && (ops.start)(run, spawned) {
            spawned += 1;
        }
        for worker in spawned..workers {
            (ops.run_inline)(run, worker);
        }
        for worker in 0..spawned {
            (ops.join)(run, worker);
        }
    }
}
