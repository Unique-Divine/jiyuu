//! Schedule parallel extraction while native passes own their resources.

use std::ffi::c_int;

#[repr(C)]
struct ParallelRun {
    _opaque: [u8; 0],
}

type Pass = unsafe extern "C" fn(*mut ParallelRun) -> c_int;

#[repr(C)]
struct Ops {
    not_found: c_int,
    prepare: unsafe extern "C" fn(*mut ParallelRun) -> bool,
    extract: Pass,
    registry: Pass,
    resolve: Pass,
    cancelled: unsafe extern "C" fn(*mut ParallelRun) -> bool,
    finish: unsafe extern "C" fn(*mut ParallelRun, c_int),
    k8s: unsafe extern "C" fn(*mut ParallelRun),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_parallel_run(
    run: *mut ParallelRun,
    ops: *const Ops,
) -> c_int {
    // SAFETY: C lends the context and operations for this call. Once prepare
    // succeeds, finish owns the result cache and spill store on every route.
    unsafe {
        let ops = &*ops;
        if !(ops.prepare)(run) {
            return ops.not_found;
        }
        for pass in [ops.extract, ops.registry] {
            let rc = pass(run);
            if rc != 0 {
                (ops.finish)(run, rc);
                return rc;
            }
            if (ops.cancelled)(run) {
                (ops.finish)(run, ops.not_found);
                return ops.not_found;
            }
        }
        let rc = (ops.resolve)(run);
        (ops.finish)(run, rc);
        if rc != 0 {
            return rc;
        }
        (ops.k8s)(run);
        if (ops.cancelled)(run) {
            ops.not_found
        } else {
            0
        }
    }
}
