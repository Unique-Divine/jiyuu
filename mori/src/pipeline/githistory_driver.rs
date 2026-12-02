//! Schedule Git-history work while native code owns the thread and result.

use std::ffi::c_int;

#[repr(C)]
struct GithistoryRun {
    _opaque: [u8; 0],
}

type Action = unsafe extern "C" fn(*mut GithistoryRun);
type Predicate = unsafe extern "C" fn(*mut GithistoryRun) -> bool;

#[repr(C)]
struct Ops {
    not_found: c_int,
    cancelled: Predicate,
    observe_skip: Action,
    start_timing: Action,
    worker_count: unsafe extern "C" fn(*mut GithistoryRun) -> c_int,
    spawn: Predicate,
    join: Action,
    compute: Action,
    log_timing: Action,
    log_skip: unsafe extern "C" fn(),
    finish: Action,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_githistory_run(
    run: *mut GithistoryRun,
    ops: *const Ops,
    frozen: bool,
    fast: bool,
) -> c_int {
    // SAFETY: C lends the context and operations until this call returns.
    // The worker borrows that context only until join.
    unsafe {
        let ops = &*ops;
        if frozen {
            if (ops.cancelled)(run) {
                return ops.not_found;
            }
            (ops.observe_skip)(run);
            return 0;
        }

        (ops.start_timing)(run);
        if fast {
            (ops.log_skip)();
        } else {
            if (ops.worker_count)(run) > 1 && (ops.spawn)(run) {
                (ops.join)(run);
            } else {
                (ops.compute)(run);
            }
            (ops.log_timing)(run);
        }
        (ops.finish)(run);
        0
    }
}
