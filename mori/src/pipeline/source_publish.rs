//! Drive source indexing into a stage and decide how to publish it.

use std::ffi::c_int;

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
    relink: Check,
    seal: Check,
    before_publish: unsafe extern "C" fn(*mut Publish),
    source_matches: Check,
    claim_lease: Check,
    commit: Action,
}

#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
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
    // The native commit operation owns both rename and any needed rollback.
    unsafe {
        let ops = &*ops;
        if (ops.cancelled)(run) {
            return ops.abort_preserve_db;
        }
        if live_noop {
            return (ops.finish_noop)(run);
        }
        if final_existed && !(ops.relink)(run) {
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
        (ops.commit)(run)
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
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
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
