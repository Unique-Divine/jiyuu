//! Drive source indexing into a stage and decide how to publish it.

use std::ffi::{CStr, c_char, c_int};

const FULL: c_int = 0;
const MODERATE: c_int = 1;
const FAST: c_int = 2;

fn coverage_rank(mode: c_int) -> u8 {
    match mode {
        FULL => 3,
        MODERATE => 2,
        FAST => 1,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_promote_coverage_mode(
    requested: c_int,
    stored: *const c_char,
) -> c_int {
    if stored.is_null() {
        return requested;
    }
    // SAFETY: The C caller retains the NUL-terminated metadata until this call returns.
    let stored = unsafe { CStr::from_ptr(stored) }.to_bytes();
    let effective = match stored {
        b"full" => FULL,
        b"moderate" => MODERATE,
        b"fast" => FAST,
        _ => return requested,
    };
    if coverage_rank(effective) > coverage_rank(requested) {
        effective
    } else {
        requested
    }
}

#[repr(C)]
struct Publish {
    _opaque: [u8; 0],
}

type Check = unsafe extern "C" fn(*mut Publish) -> bool;
type Action = unsafe extern "C" fn(*mut Publish) -> c_int;

#[repr(C)]
struct Ops {
    abort_preserve_db: c_int,
    persist_failed: c_int,
    cancelled: Check,
    finish_noop: Action,
    carry_links: Check,
    seal: Check,
    before_publish: unsafe extern "C" fn(*mut Publish),
    source_matches: Check,
    claim_lease: Check,
    commit: Action,
    link: unsafe extern "C" fn(*mut Publish),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_source_publish(
    run: *mut Publish,
    ops: *const Ops,
    staged_rc: c_int,
    live_noop: bool,
    final_existed: bool,
) -> c_int {
    if staged_rc != 0 {
        return staged_rc;
    }
    // SAFETY: C lends the context and matching operations for this call.
    // Native operations own the stage and destination state.
    unsafe {
        let ops = &*ops;
        if (ops.cancelled)(run) {
            return ops.abort_preserve_db;
        }
        if live_noop {
            return publish_then_link(run, ops, ops.finish_noop);
        }
        if final_existed && !(ops.carry_links)(run) {
            return if (ops.cancelled)(run) {
                ops.abort_preserve_db
            } else {
                ops.persist_failed
            };
        }
        if !(ops.seal)(run) {
            return ops.persist_failed;
        }
        (ops.before_publish)(run);
        if (ops.cancelled)(run) {
            return ops.abort_preserve_db;
        }
        if !(ops.seal)(run) {
            return ops.persist_failed;
        }
        if !(ops.source_matches)(run) || !(ops.claim_lease)(run) {
            return ops.abort_preserve_db;
        }
        publish_then_link(run, ops, ops.commit)
    }
}

/// Links to other repositories depend on their indexes, so they are made
/// only once this one is published. They cannot fail the run.
unsafe fn publish_then_link(
    run: *mut Publish,
    ops: &Ops,
    publish: Action,
) -> c_int {
    // SAFETY: the caller lends the context and matching operations.
    unsafe {
        let rc = publish(run);
        if rc == 0 {
            (ops.link)(run);
        }
        rc
    }
}

#[repr(C)]
struct LiveNoopOps {
    abort_preserve_db: c_int,
    discard_placeholder: unsafe extern "C" fn(*mut Publish),
    source_matches: Check,
    probe_destination: Check,
    export_artifact: Action,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_finish_live_noop(
    run: *mut Publish,
    ops: &LiveNoopOps,
) -> c_int {
    // SAFETY: Native callbacks own the placeholder, config and live path.
    unsafe {
        (ops.discard_placeholder)(run);
        if !(ops.source_matches)(run) || !(ops.probe_destination)(run) {
            return ops.abort_preserve_db;
        }
        (ops.export_artifact)(run)
    }
}

#[repr(C)]
struct SourceCommit {
    _opaque: [u8; 0],
}

type CommitStatus = unsafe extern "C" fn(*mut SourceCommit) -> c_int;
type CommitAction = unsafe extern "C" fn(*mut SourceCommit);

#[repr(C)]
struct SourceCommitOps {
    persist_failed: c_int,
    prepare: CommitStatus,
    rename_stage: CommitStatus,
    report_failure: CommitAction,
    rollback: CommitStatus,
    release: CommitStatus,
    consume: CommitAction,
    export_artifact: CommitStatus,
}

type DestinationCheck = unsafe extern "C" fn(*mut SourceCommit) -> bool;

#[repr(C)]
struct DestinationOps {
    abort_preserve_db: c_int,
    persist_failed: c_int,
    sidecars_absent: c_int,
    exists: DestinationCheck,
    remove_sidecars: DestinationCheck,
    probe_sidecars: CommitStatus,
    report_sidecars_preserved: CommitAction,
    prepare_uncopied: CommitStatus,
    prepare_store: CommitStatus,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_prepare_publish_destination(
    run: *mut SourceCommit,
    ops: &DestinationOps,
    final_existed: bool,
    backup_succeeded: bool,
) -> c_int {
    // SAFETY: C lends the destination paths and rollback state to these
    // synchronous callbacks.
    unsafe {
        let exists = (ops.exists)(run);
        if exists != final_existed {
            return ops.abort_preserve_db;
        }
        if !exists {
            // A crash can leave sidecars even when the main file is absent.
            return if (ops.remove_sidecars)(run) {
                0
            } else {
                ops.persist_failed
            };
        }
        if !backup_succeeded {
            // Sidecars may contain the only recoverable committed pages.
            if (ops.probe_sidecars)(run) != ops.sidecars_absent {
                (ops.report_sidecars_preserved)(run);
                return ops.persist_failed;
            }
            return (ops.prepare_uncopied)(run);
        }
        let rc = (ops.prepare_store)(run);
        if rc != 0 {
            rc
        } else if (ops.remove_sidecars)(run) {
            0
        } else {
            ops.persist_failed
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_source_commit(
    run: *mut SourceCommit,
    ops: &SourceCommitOps,
) -> c_int {
    // SAFETY: C lends the commit context, including its prepared destination,
    // to these synchronous operations.
    unsafe {
        let rc = (ops.prepare)(run);
        if rc != 0 {
            (ops.report_failure)(run);
            return rc;
        }
        if (ops.rename_stage)(run) != 0 {
            (ops.report_failure)(run);
            // Preparation may have quarantined the previous generation.
            (ops.rollback)(run);
            return ops.persist_failed;
        }
        // The rename already committed. Cleanup and export cannot undo it.
        (ops.release)(run);
        (ops.consume)(run);
        (ops.export_artifact)(run)
    }
}

#[repr(C)]
struct SourceRun {
    _opaque: [u8; 0],
}

type RunCheck = unsafe extern "C" fn(*mut SourceRun) -> bool;
type RunCleanup = unsafe extern "C" fn(*mut SourceRun);

#[repr(C)]
struct SourceRunOps {
    not_found: c_int,
    prepare: RunCheck,
    create_stage: RunCheck,
    redirect: RunCheck,
    build: unsafe extern "C" fn(*mut SourceRun) -> c_int,
    publish: unsafe extern "C" fn(*mut SourceRun, c_int) -> c_int,
    discard_paths: RunCleanup,
    release_test_config: RunCleanup,
}

/// Stage a source run, then publish or discard its generation.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_source_run(
    run: *mut SourceRun,
    ops: *const SourceRunOps,
) -> c_int {
    // SAFETY: C owns the run, paths and callbacks until this call returns.
    // The build callback restores the pipeline's original destination before
    // the publisher sees the completed stage.
    unsafe {
        let ops = &*ops;
        if !(ops.prepare)(run)
            || !(ops.create_stage)(run)
            || !(ops.redirect)(run)
        {
            (ops.discard_paths)(run);
            return ops.not_found;
        }
        let build_rc = (ops.build)(run);
        let rc = (ops.publish)(run, build_rc);
        (ops.discard_paths)(run);
        (ops.release_test_config)(run);
        rc
    }
}

#[repr(C)]
struct StagedRun {
    _opaque: [u8; 0],
}

type Stage = unsafe extern "C" fn(*mut StagedRun) -> c_int;

#[repr(C)]
struct StagedRunOps {
    force_full_reindex: c_int,
    prepare: Stage,
    discover: Stage,
    snapshot: Stage,
    try_incremental: Stage,
    rediscover: Stage,
    build_full: Stage,
    cleanup: unsafe extern "C" fn(*mut StagedRun),
}

/// Choose the index route and release the staged run's transient state.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_run(
    run: *mut StagedRun,
    ops: *const StagedRunOps,
) -> c_int {
    // SAFETY: C owns the context and operations for this call. Once discovery
    // begins, cleanup must release its state on both success and failure.
    unsafe {
        let ops = &*ops;
        let rc = (ops.prepare)(run);
        if rc != 0 {
            return rc;
        }

        let mut rc = (ops.discover)(run);
        if rc == 0 {
            rc = (ops.snapshot)(run);
            if rc == 0 {
                rc = (ops.try_incremental)(run);
                if rc == ops.force_full_reindex {
                    rc = (ops.rediscover)(run);
                    if rc == 0 {
                        rc = (ops.build_full)(run);
                    }
                }
            }
        }
        (ops.cleanup)(run);
        rc
    }
}

#[repr(C)]
struct StagedFullBuildOps {
    not_found: c_int,
    allocate_graph: unsafe extern "C" fn(*mut StagedRun) -> bool,
    allocate_registry: unsafe extern "C" fn(*mut StagedRun) -> bool,
    record_frozen_oom: unsafe extern "C" fn(*mut StagedRun),
    build: Stage,
    finish: unsafe extern "C" fn(*mut StagedRun),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_full_build(
    run: *mut StagedRun,
    frozen: bool,
    ops: &StagedFullBuildOps,
) -> c_int {
    // SAFETY: C lends the run and owns both allocations until staged cleanup.
    unsafe {
        let have_graph = (ops.allocate_graph)(run);
        let have_registry = (ops.allocate_registry)(run);
        if frozen && (!have_graph || !have_registry) {
            (ops.record_frozen_oom)(run);
            return ops.not_found;
        }
        let rc = (ops.build)(run);
        if rc == 0 {
            (ops.finish)(run);
        }
        rc
    }
}

#[repr(C)]
struct StagedCleanupOps {
    release_discovery: unsafe extern "C" fn(*mut StagedRun),
    transfer_baseline: unsafe extern "C" fn(*mut StagedRun),
    release_baseline: unsafe extern "C" fn(*mut StagedRun),
    release_build_inputs: unsafe extern "C" fn(*mut StagedRun),
    restore_discovery: unsafe extern "C" fn(*mut StagedRun),
    clear_override: unsafe extern "C" fn(*mut StagedRun),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_cleanup(
    run: *mut StagedRun,
    frozen: bool,
    restore_discovery: bool,
    ops: &StagedCleanupOps,
) {
    // SAFETY: Native callbacks synchronously release or transfer the run's state.
    unsafe {
        (ops.release_discovery)(run);
        if frozen {
            (ops.transfer_baseline)(run);
        } else {
            (ops.release_baseline)(run);
        }
        (ops.release_build_inputs)(run);
        if restore_discovery {
            (ops.restore_discovery)(run);
        }
        (ops.clear_override)(run);
    }
}

#[repr(C)]
struct StagedPrepareOps {
    not_found: c_int,
    abort_preserve: c_int,
    reset: Stage,
    promote: Stage,
    note_git: unsafe extern "C" fn(*mut StagedRun),
    refresh_git: Stage,
    set_macros: unsafe extern "C" fn(*mut StagedRun, bool),
    load_config: unsafe extern "C" fn(*mut StagedRun) -> bool,
    install_override: unsafe extern "C" fn(*mut StagedRun),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_prepare(
    run: *mut StagedRun,
    frozen: bool,
    ops: &StagedPrepareOps,
) -> c_int {
    // SAFETY: Native callbacks borrow the staged run and own its configuration.
    unsafe {
        let requested = (ops.reset)(run);
        let mode = if frozen {
            requested
        } else {
            (ops.promote)(run)
        };
        (ops.note_git)(run);
        if !frozen && (ops.refresh_git)(run) != 0 {
            return ops.not_found;
        }

        (ops.set_macros)(run, mode == FULL);
        if !frozen && !(ops.load_config)(run) {
            return ops.abort_preserve;
        }
        (ops.install_override)(run);
        0
    }
}

#[repr(C)]
struct StagedIncrementalOps {
    force_full_reindex: c_int,
    try_incremental: Stage,
    mark_incremental: unsafe extern "C" fn(*mut StagedRun),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_incremental(
    run: *mut StagedRun,
    frozen: bool,
    has_base: bool,
    ops: *const StagedIncrementalOps,
) -> c_int {
    // SAFETY: C provides the table and lends the context for this synchronous call.
    unsafe {
        let ops = &*ops;
        if frozen && !has_base {
            return ops.force_full_reindex;
        }
        let rc = (ops.try_incremental)(run);
        if frozen && rc >= 0 {
            (ops.mark_incremental)(run);
        }
        rc
    }
}

#[repr(C)]
struct StagedDiscoveryOps {
    discover_limit: c_int,
    resource_limit: c_int,
    not_found: c_int,
    initial: Stage,
    prepare_effective: unsafe extern "C" fn(*mut StagedRun),
    effective: Stage,
    cancelled: Stage,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_discovery(
    run: *mut StagedRun,
    rediscover: bool,
    promoted: bool,
    ops: &StagedDiscoveryOps,
) -> c_int {
    // SAFETY: The callbacks synchronously borrow the native run. C owns the
    // discovered files and reporting lists, including the requested originals.
    unsafe {
        let rc = if rediscover {
            if !promoted {
                return 0;
            }
            (ops.prepare_effective)(run);
            (ops.effective)(run)
        } else {
            (ops.initial)(run)
        };
        if rc == ops.discover_limit {
            ops.resource_limit
        } else if rc != 0 || (ops.cancelled)(run) != 0 {
            ops.not_found
        } else {
            0
        }
    }
}

#[repr(C)]
struct StagedSnapshotOps {
    discover_limit: c_int,
    resource_limit: c_int,
    abort_preserve: c_int,
    frozen: Stage,
    promoted: Stage,
    ordinary: Stage,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_snapshot(
    run: *mut StagedRun,
    frozen: bool,
    promoted: bool,
    ops: &StagedSnapshotOps,
) -> c_int {
    let build = if frozen {
        ops.frozen
    } else if promoted {
        ops.promoted
    } else {
        ops.ordinary
    };
    // SAFETY: The native builder borrows the run and owns its manifest.
    match unsafe { build(run) } {
        0 => 0,
        rc if rc == ops.discover_limit => ops.resource_limit,
        _ => ops.abort_preserve,
    }
}

#[repr(C)]
struct StagedGeneration {
    _opaque: [u8; 0],
}

#[repr(C)]
struct StagedGenerationOps {
    force_full_reindex: c_int,
    abort_preserve_db: c_int,
    current_format: c_int,
    open_stage: unsafe extern "C" fn(*mut StagedGeneration) -> bool,
    read_format: unsafe extern "C" fn(*mut StagedGeneration) -> c_int,
    mark_format_migration: unsafe extern "C" fn(*mut StagedGeneration, c_int),
    run_incremental: unsafe extern "C" fn(*mut StagedGeneration) -> c_int,
    remove_for_rebuild: unsafe extern "C" fn(*mut StagedGeneration) -> bool,
}

/// Route an existing staged generation to incremental work or a full rebuild.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_staged_generation(
    stage: *mut StagedGeneration,
    ops: *const StagedGenerationOps,
) -> c_int {
    // SAFETY: C lends the operations and owns the stage and its path until
    // this call returns. A failed open leaves no stage to move or remove.
    unsafe {
        let ops = &*ops;
        if !(ops.open_stage)(stage) {
            return ops.force_full_reindex;
        }
        let format = (ops.read_format)(stage);
        let rc = if format == ops.current_format {
            (ops.run_incremental)(stage)
        } else {
            (ops.mark_format_migration)(stage, format);
            ops.force_full_reindex
        };
        if rc == ops.force_full_reindex && !(ops.remove_for_rebuild)(stage) {
            return ops.abort_preserve_db;
        }
        rc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESERVE: c_int = -5;
    const NOT_FOUND: c_int = -1;

    /// The steps that ran, the one that fails, and the last step's status.
    #[derive(Default)]
    struct Trace {
        steps: String,
        fails: char,
        status: c_int,
    }

    /// Record one step and say whether it succeeds.
    ///
    /// # Safety
    /// `run` points to a live [`Trace`] that nothing else borrows.
    unsafe fn step<T>(run: *mut T, name: char) -> bool {
        // SAFETY: the caller upholds it.
        let trace = unsafe { &mut *run.cast::<Trace>() };
        trace.steps.push(name);
        trace.fails != name
    }

    /// Record the step whose status the run returns.
    ///
    /// # Safety
    /// As for [`step`].
    unsafe fn status<T>(run: *mut T, name: char) -> c_int {
        // SAFETY: the caller upholds it.
        unsafe {
            step(run, name);
            (*run.cast::<Trace>()).status
        }
    }

    unsafe extern "C" fn discard(run: *mut Publish) {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'D') };
    }
    unsafe extern "C" fn matches(run: *mut Publish) -> bool {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'C') }
    }
    unsafe extern "C" fn probe(run: *mut Publish) -> bool {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'P') }
    }
    unsafe extern "C" fn export(run: *mut Publish) -> c_int {
        // SAFETY: the test lends a live trace.
        unsafe { status(run, 'E') }
    }

    #[test]
    fn a_noop_drops_its_placeholder_before_it_checks_anything() {
        const OPS: LiveNoopOps = LiveNoopOps {
            abort_preserve_db: PRESERVE,
            discard_placeholder: discard,
            source_matches: matches,
            probe_destination: probe,
            export_artifact: export,
        };
        for (fails, exported, rc, steps) in [
            ('C', 17, PRESERVE, "DC"),
            ('P', -19, PRESERVE, "DCP"),
            (' ', 0, 0, "DCPE"),
            (' ', -19, -19, "DCPE"),
            (' ', 19, 19, "DCPE"),
        ] {
            let mut trace = Trace {
                fails,
                status: exported,
                ..Trace::default()
            };
            let run = (&raw mut trace).cast();
            // SAFETY: the trace outlives the call and matches the callbacks.
            assert_eq!(unsafe { cbm_rust_finish_live_noop(run, &OPS) }, rc);
            assert_eq!(trace.steps, steps);
        }
    }

    unsafe extern "C" fn graph(run: *mut StagedRun) -> bool {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'G') }
    }
    unsafe extern "C" fn registry(run: *mut StagedRun) -> bool {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'R') }
    }
    unsafe extern "C" fn record_oom(run: *mut StagedRun) {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'O') };
    }
    unsafe extern "C" fn build(run: *mut StagedRun) -> c_int {
        // SAFETY: the test lends a live trace.
        unsafe { status(run, 'B') }
    }
    unsafe extern "C" fn finish(run: *mut StagedRun) {
        // SAFETY: the test lends a live trace.
        unsafe { step(run, 'F') };
    }

    #[test]
    fn only_a_frozen_build_stops_when_an_allocation_fails() {
        const OPS: StagedFullBuildOps = StagedFullBuildOps {
            not_found: NOT_FOUND,
            allocate_graph: graph,
            allocate_registry: registry,
            record_frozen_oom: record_oom,
            build,
            finish,
        };
        for (frozen, fails, built, rc, steps) in [
            (true, 'G', 0, NOT_FOUND, "GRO"),
            (true, 'R', 0, NOT_FOUND, "GRO"),
            (true, ' ', 0, 0, "GRBF"),
            (false, 'G', 0, 0, "GRBF"),
            (false, 'R', 0, 0, "GRBF"),
            (false, ' ', 9, 9, "GRB"),
        ] {
            let mut trace = Trace {
                fails,
                status: built,
                ..Trace::default()
            };
            let run = (&raw mut trace).cast();
            // SAFETY: the trace outlives the call and matches the callbacks.
            let ended = unsafe { cbm_rust_staged_full_build(run, frozen, &OPS) };
            assert_eq!(ended, rc);
            assert_eq!(trace.steps, steps);
        }
    }
}
