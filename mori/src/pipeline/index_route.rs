//! Choose the update route for an existing generation using C-owned proofs.

#[cfg(feature = "native-engine-abi")]
use std::ffi::{CStr, c_char};
use std::ffi::{c_int, c_void};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
#[cfg_attr(not(test), allow(dead_code, reason = "C supplies the plan result"))]
enum Plan {
    Declined = 0,
    Ready = 1,
    Fatal = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
enum Route {
    Noop = 0,
    Closure = 1,
    FullMode = 2,
    FullDeclined = 3,
    Fatal = 4,
}

type Exact = unsafe extern "C" fn(*mut c_void) -> bool;
#[cfg(feature = "native-engine-abi")]
#[repr(C)]
#[derive(Default)]
struct ExactCoverage {
    mode: *const c_char,
    version: c_int,
    hashes_complete: bool,
    unresolved_complete: bool,
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct DocReasonCount {
    reason: *const c_char,
    count: c_int,
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
#[derive(Default)]
struct ExactDocSummary {
    reasons: *const DocReasonCount,
    count: c_int,
    present: bool,
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct ExactGenerationOps {
    store_ok: c_int,
    coverage_version: c_int,
    read_coverage:
        unsafe extern "C" fn(*mut c_void, *mut ExactCoverage) -> c_int,
    read_docs: unsafe extern "C" fn(*mut c_void, *mut ExactDocSummary) -> c_int,
    release_docs: Action,
    compare_manifests: Exact,
    release_coverage: Action,
}

#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_incremental_exact_generation(
    data: *mut c_void,
    ops: &ExactGenerationOps,
    mode: *const c_char,
    metadata_current: &mut bool,
    doc_links_current: &mut bool,
) -> bool {
    // SAFETY: Native callbacks keep their returned strings and rows valid until
    // the corresponding release. A positive successful row count implies a
    // valid array of that length, with a string for every reason.
    unsafe {
        let mut coverage = ExactCoverage::default();
        let metadata_ok = (ops.read_coverage)(data, &mut coverage)
            == ops.store_ok
            && coverage.version == ops.coverage_version
            && coverage.hashes_complete
            && coverage.unresolved_complete
            && !coverage.mode.is_null()
            && CStr::from_ptr(coverage.mode) == CStr::from_ptr(mode);

        let mut docs_ok = false;
        if metadata_ok {
            let mut docs = ExactDocSummary::default();
            docs_ok = (ops.read_docs)(data, &mut docs) == ops.store_ok
                && docs.present
                && (docs.count <= 0
                    || std::slice::from_raw_parts(
                        docs.reasons,
                        docs.count as usize,
                    )
                    .iter()
                    .all(|row| CStr::from_ptr(row.reason) != c"error"));
            (ops.release_docs)(data);
        }

        let exact = docs_ok && (ops.compare_manifests)(data);
        (ops.release_coverage)(data);
        *metadata_current = metadata_ok;
        *doc_links_current = docs_ok;
        exact
    }
}

type TryPlan = unsafe extern "C" fn(*mut c_void) -> Plan;

type RouteAction = unsafe extern "C" fn(*mut c_void) -> c_int;

#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_index_live_route(
    proof: *mut c_void,
    live_pending: bool,
    exact: Exact,
    noop: RouteAction,
    staged: RouteAction,
) -> c_int {
    // SAFETY: C lends the live proof context and its matching callbacks.
    let action = if live_pending && unsafe { exact(proof) } {
        noop
    } else {
        staged
    };
    // SAFETY: the selected action operates on the same live context.
    unsafe { action(proof) }
}

#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_index_staged_route(
    proof: *mut c_void,
    force_full_on_mismatch: bool,
    exact: Exact,
    plan: TryPlan,
) -> Route {
    // SAFETY: C lends these matching callbacks and the staged proof context.
    // Exact proof populates metadata the closure planner consumes.
    if unsafe { exact(proof) } {
        return Route::Noop;
    }
    if force_full_on_mismatch {
        return Route::FullMode;
    }
    // SAFETY: exact proof has run once, and the same context is still live.
    match unsafe { plan(proof) } {
        Plan::Ready => Route::Closure,
        Plan::Declined => Route::FullDeclined,
        Plan::Fatal => Route::Fatal,
    }
}

type Check = unsafe extern "C" fn(*mut c_void) -> bool;
type Action = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
struct IncrementalEntryOps {
    not_found: c_int,
    abort_preserve: c_int,
    force_full: c_int,
    open_store: Check,
    read_hashes: Check,
    release_hashes: Action,
    close_store: Action,
    exact: Exact,
    plan: TryPlan,
    note_route: unsafe extern "C" fn(*mut c_void, Route),
    note_outcome: unsafe extern "C" fn(*mut c_void, Route) -> c_int,
    classify_absent: Check,
    read_coverage: Check,
    discard_preparation: Action,
    materialize: Action,
    execute: RouteAction,
}

#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn mori_run_incremental_entry(
    entry: *mut c_void,
    proof: *mut c_void,
    force_full_on_mismatch: bool,
    ops: &IncrementalEntryOps,
) -> c_int {
    // SAFETY: C owns the entry and proof during these synchronous calls.
    // Execution takes the prepared state; every earlier exit releases its
    // own store and any state it has acquired.
    unsafe {
        if !(ops.open_store)(entry) {
            return ops.not_found;
        }
        if !(ops.read_hashes)(entry) {
            (ops.close_store)(entry);
            return ops.abort_preserve;
        }

        let route = cbm_rust_index_staged_route(
            proof,
            force_full_on_mismatch,
            ops.exact,
            ops.plan,
        );
        (ops.note_route)(entry, route);
        if route != Route::Closure {
            (ops.release_hashes)(entry);
            (ops.close_store)(entry);
            let fatal = (ops.note_outcome)(entry, route);
            return match route {
                Route::Noop => 0,
                Route::Fatal if fatal != 0 => fatal,
                Route::Fatal => ops.abort_preserve,
                _ => ops.force_full,
            };
        }

        (ops.note_outcome)(entry, route);
        let classification_complete = (ops.classify_absent)(entry);
        (ops.release_hashes)(entry);
        // Publication replaces the whole manifest, so a partial purge would
        // strand graph rows whose old hash was removed.
        if !classification_complete || !(ops.read_coverage)(entry) {
            (ops.discard_preparation)(entry);
            return ops.abort_preserve;
        }
        (ops.materialize)(entry);
        (ops.execute)(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Proof {
        exact: bool,
        planner_result: Plan,
        exact_calls: u8,
        plan_calls: u8,
    }

    unsafe extern "C" fn exact(proof: *mut c_void) -> bool {
        // SAFETY: the test passes a live, exclusively borrowed Proof.
        let proof = unsafe { &mut *proof.cast::<Proof>() };
        proof.exact_calls += 1;
        proof.exact
    }

    unsafe extern "C" fn plan(proof: *mut c_void) -> Plan {
        // SAFETY: the test passes a live, exclusively borrowed Proof.
        let proof = unsafe { &mut *proof.cast::<Proof>() };
        proof.plan_calls += 1;
        if proof.exact_calls == 1 {
            proof.planner_result
        } else {
            Plan::Fatal
        }
    }

    unsafe extern "C" fn noop(_: *mut c_void) -> c_int {
        0
    }

    unsafe extern "C" fn staged(_: *mut c_void) -> c_int {
        -2
    }

    #[test]
    fn live_route_calls_only_the_selected_action_and_returns_its_status() {
        for (live_pending, is_exact, expected, exact_calls) in [
            (true, true, 0, 1),
            (true, false, -2, 1),
            (false, true, -2, 0),
        ] {
            let mut proof = Proof {
                exact: is_exact,
                planner_result: Plan::Declined,
                exact_calls: 0,
                plan_calls: 0,
            };
            // SAFETY: the callbacks accept this live Proof.
            let rc = unsafe {
                cbm_rust_index_live_route(
                    (&raw mut proof).cast(),
                    live_pending,
                    exact,
                    noop,
                    staged,
                )
            };
            assert_eq!(rc, expected);
            assert_eq!(proof.exact_calls, exact_calls);
        }
    }

    #[test]
    fn staged_route_orders_proofs_and_preserves_fatal_results() {
        for (is_exact, force_full, planner_result, expected, plan_calls) in [
            (true, true, Plan::Fatal, Route::Noop, 0),
            (false, true, Plan::Ready, Route::FullMode, 0),
            (false, false, Plan::Ready, Route::Closure, 1),
            (false, false, Plan::Declined, Route::FullDeclined, 1),
            (false, false, Plan::Fatal, Route::Fatal, 1),
        ] {
            let mut proof = Proof {
                exact: is_exact,
                planner_result,
                exact_calls: 0,
                plan_calls: 0,
            };
            // SAFETY: both callbacks read only this live Proof.
            let route = unsafe {
                cbm_rust_index_staged_route(
                    (&raw mut proof).cast(),
                    force_full,
                    exact,
                    plan,
                )
            };
            assert_eq!(route, expected);
            assert_eq!((proof.exact_calls, proof.plan_calls), (1, plan_calls));
        }
    }

    struct EntryWitness {
        calls: Vec<&'static str>,
        fatal: c_int,
    }

    macro_rules! entry_action {
        ($name:ident) => {
            unsafe extern "C" fn $name(entry: *mut c_void) {
                // SAFETY: the native entry test gives these callbacks an EntryWitness.
                unsafe { &mut *entry.cast::<EntryWitness>() }
                    .calls
                    .push(stringify!($name));
            }
        };
    }

    entry_action!(release_hashes);
    entry_action!(close_store);
    entry_action!(unexpected);

    unsafe extern "C" fn acquire(entry: *mut c_void) -> bool {
        // SAFETY: the test gives these callbacks an EntryWitness.
        unsafe { &mut *entry.cast::<EntryWitness>() }
            .calls
            .push("acquire");
        true
    }

    unsafe extern "C" fn note_route(entry: *mut c_void, _: Route) {
        // SAFETY: the test gives these callbacks an EntryWitness.
        unsafe { &mut *entry.cast::<EntryWitness>() }
            .calls
            .push("note_route");
    }

    unsafe extern "C" fn note_outcome(entry: *mut c_void, _: Route) -> c_int {
        // SAFETY: the test gives these callbacks an EntryWitness.
        let witness = unsafe { &mut *entry.cast::<EntryWitness>() };
        witness.calls.push("note_outcome");
        witness.fatal
    }

    #[test]
    fn incremental_entry_preserves_fatal_status_after_releasing_proof_resources()
    {
        let ops = IncrementalEntryOps {
            not_found: -1,
            abort_preserve: -2,
            force_full: -3,
            open_store: acquire,
            read_hashes: acquire,
            release_hashes,
            close_store,
            exact,
            plan,
            note_route,
            note_outcome,
            classify_absent: acquire,
            read_coverage: acquire,
            discard_preparation: unexpected,
            materialize: unexpected,
            execute: staged,
        };
        for (fatal, expected) in [(0, -2), (-41, -41)] {
            let mut witness = EntryWitness {
                calls: Vec::new(),
                fatal,
            };
            let mut proof = Proof {
                exact: false,
                planner_result: Plan::Fatal,
                exact_calls: 0,
                plan_calls: 0,
            };
            // SAFETY: the callbacks operate on the two live test contexts.
            let rc = unsafe {
                mori_run_incremental_entry(
                    (&raw mut witness).cast(),
                    (&raw mut proof).cast(),
                    false,
                    &ops,
                )
            };
            assert_eq!(rc, expected);
            assert_eq!(
                witness.calls,
                [
                    "acquire",
                    "acquire",
                    "note_route",
                    "release_hashes",
                    "close_store",
                    "note_outcome"
                ],
            );
        }
    }
}
