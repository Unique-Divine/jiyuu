//! Schedule closure repair and native worker groups.

use std::ffi::{c_int, c_void};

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
    refresh_git: Check,
    publish: Step,
    finish: unsafe extern "C" fn(*mut ClosureRun, c_int),
}

/// `git_only` says that no file changed, only the commit or the branch. Then
/// the graph stays as it is, except for what Git says about it.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_execute(
    run: *mut ClosureRun,
    ops: &Ops,
    git_only: bool,
) -> c_int {
    // SAFETY: C lends the run and its operation table for the duration of this
    // synchronous call. Finish owns cleanup after any attempted stage.
    unsafe {
        let status = (|| {
            if !(ops.open_stage)(run) {
                return ops.force_full;
            }
            if git_only {
                return if (ops.refresh_git)(run) {
                    (ops.publish)(run)
                } else {
                    ops.force_full
                };
            }
            if !(ops.snapshot_and_purge)(run) || !(ops.rehydrate)(run) {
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
struct OpenStageOps {
    prepare: unsafe extern "C" fn(*mut ClosureRun),
    clone: Check,
    open: Check,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_open_stage(
    run: *mut ClosureRun,
    ops: &OpenStageOps,
) -> bool {
    // SAFETY: The caller lends its state and matching callbacks for this call.
    unsafe {
        (ops.prepare)(run);
        (ops.clone)(run) && (ops.open)(run)
    }
}

type PurgeCheck = unsafe extern "C" fn(*mut c_void) -> bool;

#[repr(C)]
struct PurgeOps {
    load_build_declarers: unsafe extern "C" fn(*mut c_void),
    load_image_components: PurgeCheck,
    build_purge_paths: PurgeCheck,
    snapshot_inbound: PurgeCheck,
    purge: PurgeCheck,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_prepare_purge(
    run: *mut c_void,
    ops: &PurgeOps,
) -> bool {
    // SAFETY: The caller lends its state and callbacks for this synchronous call.
    unsafe {
        (ops.load_build_declarers)(run);
        (ops.load_image_components)(run)
            && (ops.build_purge_paths)(run)
            && (ops.snapshot_inbound)(run)
            && (ops.purge)(run)
    }
}

#[repr(C)]
struct RehydrateRun {
    _opaque: [u8; 0],
}

#[derive(Default)]
#[repr(C)]
struct DecodedRows {
    counts: *const c_int,
    count: c_int,
}

type RehydrateCheck = unsafe extern "C" fn(*mut RehydrateRun) -> bool;

#[repr(C)]
struct RehydrateOps {
    create_graph: RehydrateCheck,
    preseed: RehydrateCheck,
    load_envjoin: RehydrateCheck,
    seed_registry: RehydrateCheck,
    decode: unsafe extern "C" fn(*mut RehydrateRun, *mut DecodedRows) -> bool,
    reject_decode: unsafe extern "C" fn(*mut RehydrateRun, c_int),
    assemble: unsafe extern "C" fn(*mut RehydrateRun, i64) -> bool,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_rehydrate(
    run: *mut RehydrateRun,
    ops: &RehydrateOps,
) -> bool {
    // SAFETY: C owns the run and retains the decoded counts after joining every
    // worker. The counts stay readable until the synchronous driver returns.
    unsafe {
        if !(ops.create_graph)(run)
            || !(ops.preseed)(run)
            || !(ops.load_envjoin)(run)
            || !(ops.seed_registry)(run)
        {
            return false;
        }
        decode_rows(run, ops)
            .is_some_and(|total| total == 0 || (ops.assemble)(run, total))
    }
}

/// Whether this version can read every stored row. An older version can have
/// written them, and then its graph is out of date as well.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_rows_readable(
    run: *mut RehydrateRun,
    ops: &RehydrateOps,
) -> bool {
    // SAFETY: The caller lends its state and callbacks for this call.
    unsafe { decode_rows(run, ops).is_some() }
}

/// Decode the stored rows and return the number of their definitions.
unsafe fn decode_rows(
    run: *mut RehydrateRun,
    ops: &RehydrateOps,
) -> Option<i64> {
    // SAFETY: C owns the run and retains the decoded counts after joining every
    // worker. The counts stay readable until the caller returns.
    unsafe {
        let mut decoded = DecodedRows::default();
        if !(ops.decode)(run, &mut decoded) {
            return None;
        }
        let mut total = 0_i64;
        for row in 0..decoded.count {
            let count = *decoded.counts.add(row as usize);
            if count < 0 {
                (ops.reject_decode)(run, row);
                return None;
            }
            total += i64::from(count);
        }
        Some(total)
    }
}

#[repr(C)]
struct RebuildRun {
    _opaque: [u8; 0],
}

type RebuildStep = unsafe extern "C" fn(*mut RebuildRun) -> c_int;

#[repr(C)]
struct RebuildOps {
    files: RebuildStep,
    k8s: RebuildStep,
    cancel: RebuildStep,
    postpasses: RebuildStep,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_rebuild(
    run: *mut RebuildRun,
    ops: &RebuildOps,
) -> c_int {
    for step in [ops.files, ops.k8s, ops.cancel, ops.postpasses] {
        // SAFETY: The native wrapper lends its rebuild context and performs
        // teardown after this call returns, including on phase failure.
        let status = unsafe { step(run) };
        if status != 0 {
            return status;
        }
    }
    0
}

type PatchStep = unsafe extern "C" fn(*mut c_void) -> c_int;

#[repr(C)]
struct PatchOps {
    image_guard: PatchStep,
    doc_merge: PatchStep,
    clear_build_edges: PatchStep,
    clear_env_edges: PatchStep,
    patch_graph: PatchStep,
    prune_process: PatchStep,
    prune_image: PatchStep,
    prune_route: PatchStep,
    refresh_git: PatchStep,
    relatedness: PatchStep,
    complexity: PatchStep,
    importance: PatchStep,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_patch(
    run: *mut c_void,
    ops: &PatchOps,
) -> bool {
    // SAFETY: The native caller lends the context and matching synchronous
    // operations. Native code owns the staging transaction and its resources.
    unsafe {
        (ops.image_guard)(run) == 0
            && (ops.doc_merge)(run) == 0
            && (ops.clear_build_edges)(run) >= 0
            && (ops.clear_env_edges)(run) >= 0
            && (ops.patch_graph)(run) == 0
            && (ops.prune_process)(run) >= 0
            && (ops.prune_image)(run) >= 0
            && (ops.prune_route)(run) >= 0
            && (ops.refresh_git)(run) == 0
            && (ops.relatedness)(run) == 0
            && (ops.complexity)(run) == 0
            && (ops.importance)(run) == 0
    }
}

type WorkerAction = unsafe extern "C" fn(*mut c_void, c_int);

#[repr(C)]
struct WorkerOps {
    start: unsafe extern "C" fn(*mut c_void, c_int) -> bool,
    run_inline: WorkerAction,
    join: WorkerAction,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_run_workers(
    run: *mut c_void,
    ops: &WorkerOps,
    workers: c_int,
) {
    // SAFETY: C owns the work arguments and their storage until the
    // successful starts are joined.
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
