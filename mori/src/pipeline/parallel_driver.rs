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

#[repr(C)]
struct ExtractAggregate {
    _opaque: [u8; 0],
}

#[repr(C)]
struct ExtractTotals {
    nodes: c_int,
    errors: c_int,
}

type AggregateAction = unsafe extern "C" fn(*mut ExtractAggregate);
type AggregateCheck = unsafe extern "C" fn(*mut ExtractAggregate) -> bool;
type WorkerAction = unsafe extern "C" fn(*mut ExtractAggregate, c_int);
type WorkerStatus = unsafe extern "C" fn(*mut ExtractAggregate, c_int) -> c_int;

#[repr(C)]
struct AggregateOps {
    abort_preserve: c_int,
    abort_over_budget: c_int,
    not_found: c_int,
    has_buffer: unsafe extern "C" fn(*mut ExtractAggregate, c_int) -> bool,
    merge_buffer: WorkerStatus,
    release_buffer:
        unsafe extern "C" fn(*mut ExtractAggregate, c_int) -> ExtractTotals,
    finish_merge: unsafe extern "C" fn(*mut ExtractAggregate, c_int),
    diagnostic_count: WorkerStatus,
    drain_diagnostic: unsafe extern "C" fn(*mut ExtractAggregate, c_int, c_int),
    release_worker_diagnostics: WorkerAction,
    release_diagnostics: AggregateAction,
    merge_packages: AggregateAction,
    release_workers: AggregateAction,
    declarations_failed: AggregateCheck,
    over_budget: AggregateCheck,
    cancelled: AggregateCheck,
    report_failure: unsafe extern "C" fn(*mut ExtractAggregate, bool),
    report_success: unsafe extern "C" fn(*mut ExtractAggregate, c_int, c_int),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_aggregate(
    run: *mut ExtractAggregate,
    workers: c_int,
    have_diagnostics: bool,
    ops: &AggregateOps,
) -> c_int {
    let mut totals = ExtractTotals {
        nodes: 0,
        errors: 0,
    };
    let mut merge_failed = false;
    // SAFETY: The native caller has joined every worker and lends the run
    // and ordered worker slots for this synchronous call. The native
    // callbacks own the graph, records and resources and release them.
    unsafe {
        for worker in 0..workers {
            if !(ops.has_buffer)(run, worker) {
                continue;
            }
            if !merge_failed {
                merge_failed = (ops.merge_buffer)(run, worker) != 0;
            }
            let worker_totals = (ops.release_buffer)(run, worker);
            totals.nodes = totals.nodes.wrapping_add(worker_totals.nodes);
            totals.errors = totals.errors.wrapping_add(worker_totals.errors);
        }
        (ops.finish_merge)(run, totals.nodes);

        if have_diagnostics {
            for worker in 0..workers {
                for record in 0..(ops.diagnostic_count)(run, worker) {
                    (ops.drain_diagnostic)(run, worker, record);
                }
                (ops.release_worker_diagnostics)(run, worker);
            }
            (ops.release_diagnostics)(run);
        }
        (ops.merge_packages)(run);
        (ops.release_workers)(run);

        if (ops.declarations_failed)(run) {
            (ops.report_failure)(run, true);
            return ops.abort_preserve;
        }
        if (ops.over_budget)(run) {
            return ops.abort_over_budget;
        }
        if merge_failed {
            (ops.report_failure)(run, false);
            return ops.abort_preserve;
        }
        if (ops.cancelled)(run) {
            return ops.not_found;
        }
        (ops.report_success)(run, totals.nodes, totals.errors);
    }
    0
}
