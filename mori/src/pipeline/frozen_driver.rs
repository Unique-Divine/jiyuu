//! Coordinate a frozen candidate while native operations own its data and stage.

use std::ffi::c_int;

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
