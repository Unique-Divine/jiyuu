//! Coordinate a frozen candidate while native operations own its data and stage.

use std::ffi::{c_int, c_uint, c_void};

#[repr(C)]
struct FrozenRun {
    _opaque: [u8; 0],
}

type Check = unsafe extern "C" fn(*const FrozenRun) -> bool;
type Action = unsafe extern "C" fn(*mut FrozenRun) -> c_int;

#[repr(C)]
struct Ops {
    invalid: c_int,
    busy: c_int,
    cancelled_status: c_int,
    io: c_int,
    ready: Check,
    try_lock: unsafe extern "C" fn() -> bool,
    enter: unsafe extern "C" fn(*mut FrozenRun),
    cancelled: Check,
    directories: unsafe extern "C" fn(*const FrozenRun, bool) -> c_int,
    create_stage: unsafe extern "C" fn(*mut FrozenRun) -> bool,
    stage_io_failed: Check,
    run_stage: Action,
    seal: Check,
    before_publish: unsafe extern "C" fn(*mut FrozenRun),
    reconcile: Action,
    diagnostic: unsafe extern "C" fn(*const FrozenRun) -> c_int,
    commit: Action,
    release_stage: unsafe extern "C" fn(*mut FrozenRun, bool) -> bool,
    leave: unsafe extern "C" fn(*mut FrozenRun, bool),
}

fn status(rc: c_int) -> Result<(), c_int> {
    if rc == 0 { Ok(()) } else { Err(rc) }
}

#[repr(C)]
struct OutcomeCodes {
    ok: c_int,
    io: c_int,
    cancelled: c_int,
    limit: c_int,
    oom: c_int,
    pipeline_error: c_int,
    input_changed: c_int,
    raw_resource_limit: c_int,
    raw_over_budget: c_int,
    raw_persist_failed: c_int,
    raw_discover_limit: c_int,
    diagnostic_oom: c_uint,
    diagnostic_recorded: c_uint,
}

type OutcomeCancelled = unsafe extern "C" fn(*const c_void) -> bool;

#[repr(C)]
struct StageOutcomeOps {
    failure: unsafe extern "C" fn(*const c_void) -> c_int,
    cancelled: OutcomeCancelled,
    diagnostic_flags: unsafe extern "C" fn(*const c_void) -> c_uint,
}

#[repr(C)]
struct ReconcileOutcomeOps {
    build: unsafe extern "C" fn(*mut c_void) -> c_int,
    equal: unsafe extern "C" fn(*mut c_void) -> bool,
    release: unsafe extern "C" fn(*mut c_void),
    cancelled: OutcomeCancelled,
}

#[unsafe(no_mangle)]
extern "C" fn mori_frozen_diagnostic_status(
    flags: c_uint,
    codes: &OutcomeCodes,
) -> c_int {
    if flags & codes.diagnostic_oom != 0 {
        codes.oom
    } else if flags & !codes.diagnostic_recorded != 0 {
        codes.pipeline_error
    } else {
        codes.ok
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_frozen_stage_outcome(
    run: *const c_void,
    rc: c_int,
    ops: &StageOutcomeOps,
    codes: &OutcomeCodes,
) -> c_int {
    // SAFETY: C owns the frozen context and makes each callback valid for
    // this call. Cancellation can latch an external flag in that context.
    unsafe {
        if (ops.failure)(run) == codes.io {
            return codes.io;
        }
        if (ops.cancelled)(run) {
            return codes.cancelled;
        }
        let failure = (ops.failure)(run);
        if failure != codes.ok {
            return failure;
        }
        if rc == codes.raw_resource_limit || rc == codes.raw_over_budget {
            return codes.limit;
        }
        if rc == codes.raw_persist_failed {
            return codes.io;
        }
        if rc == 0 {
            return mori_frozen_diagnostic_status(
                (ops.diagnostic_flags)(run),
                codes,
            );
        }
    }
    codes.pipeline_error
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_frozen_reconcile_outcome(
    run: *mut c_void,
    ops: &ReconcileOutcomeOps,
    codes: &OutcomeCodes,
) -> c_int {
    // SAFETY: C owns the run context and stores any fresh manifest there.
    // The release callback handles both successful and failed builds.
    unsafe {
        let rc = (ops.build)(run);
        let equal = rc == 0 && (ops.equal)(run);
        (ops.release)(run);
        if (ops.cancelled)(run) {
            return codes.cancelled;
        }
        if rc == codes.raw_discover_limit {
            return codes.limit;
        }
        if rc != 0 {
            return codes.io;
        }
        if equal { codes.ok } else { codes.input_changed }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_frozen_run(
    run: *mut FrozenRun,
    ops: *const Ops,
) -> c_int {
    // SAFETY: C lends the context and its matching operations for this call.
    // After locking, leave always restores configuration and releases the lock.
    unsafe {
        let ops = &*ops;
        if !(ops.ready)(run) {
            return ops.invalid;
        }
        if !(ops.try_lock)() {
            return ops.busy;
        }
        (ops.enter)(run);

        let result = (|| {
            if (ops.cancelled)(run) {
                return Err(ops.cancelled_status);
            }
            status((ops.directories)(run, true))?;
            if !(ops.create_stage)(run) {
                return Err(ops.io);
            }

            let staged = (|| {
                if (ops.stage_io_failed)(run) {
                    return Err(ops.io);
                }
                status((ops.run_stage)(run))?;
                if (ops.cancelled)(run) {
                    return Err(ops.cancelled_status);
                }
                if !(ops.seal)(run) {
                    return Err(ops.io);
                }
                (ops.before_publish)(run);
                if (ops.cancelled)(run) {
                    return Err(ops.cancelled_status);
                }
                if !(ops.seal)(run) {
                    return Err(ops.io);
                }
                status((ops.reconcile)(run))?;
                status((ops.directories)(run, false))?;
                if (ops.cancelled)(run) {
                    return Err(ops.cancelled_status);
                }
                status((ops.diagnostic)(run))?;
                status((ops.commit)(run))
            })();

            if !(ops.release_stage)(run, staged.is_err()) {
                return Err(ops.io);
            }
            staged
        })();

        (ops.leave)(run, result.is_ok());
        result.err().unwrap_or(0)
    }
}
