//! Validate a closure repair and hand its closed stage to the shared publisher.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
struct ClosurePublish {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Pipeline {
    _opaque: [u8; 0],
}

#[repr(C)]
struct FileHash {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Store {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Ops {
    force_full: c_int,
    abort_preserve_db: c_int,
    discover_limit: c_int,
    resource_limit: c_int,
    before_manifest: Option<unsafe extern "C" fn()>,
    cancelled: unsafe extern "C" fn(*mut Pipeline) -> bool,
    replace_surfaces:
        unsafe extern "C" fn(*const ClosurePublish, *mut Store) -> bool,
    refresh_project:
        unsafe extern "C" fn(*mut Pipeline, *mut Store, *const c_char) -> bool,
    install: unsafe extern "C" fn(
        *const ClosurePublish,
        *mut c_char,
        *const FileHash,
        c_int,
    ) -> c_int,
}

unsafe extern "C" {
    fn cbm_pipeline_build_fresh_semantic_manifest(
        pipeline: *mut Pipeline,
        project: *const c_char,
        out: *mut *mut FileHash,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_pipeline_semantic_manifests_equal(
        baseline: *const FileHash,
        baseline_count: c_int,
        fresh: *const FileHash,
        fresh_count: c_int,
    ) -> bool;
    fn cbm_pipeline_free_semantic_manifest(
        manifest: *mut FileHash,
        count: c_int,
    );
    fn cbm_store_close(store: *mut c_void);
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

#[derive(Default)]
struct Manifest {
    rows: *mut FileHash,
    count: c_int,
}

impl Drop for Manifest {
    fn drop(&mut self) {
        // SAFETY: The native builder initialized these outputs, or they are null and zero.
        unsafe { cbm_pipeline_free_semantic_manifest(self.rows, self.count) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_publish(
    run: *const ClosurePublish,
    ops: &Ops,
    pipeline: *mut Pipeline,
    project: *const c_char,
    baseline: *const FileHash,
    baseline_count: c_int,
    staging: &mut *mut Store,
    stage: &mut *mut c_char,
) -> c_int {
    // SAFETY: C lends all arguments and retains valid store/path slots for
    // the call. The callbacks run synchronously and do not alias the slots.
    unsafe {
        if (ops.cancelled)(pipeline) {
            return ops.abort_preserve_db;
        }
        if let Some(before_manifest) = ops.before_manifest {
            before_manifest();
            if (ops.cancelled)(pipeline) {
                return ops.abort_preserve_db;
            }
        }
        let mut fresh = Manifest::default();
        let rc = cbm_pipeline_build_fresh_semantic_manifest(
            pipeline,
            project,
            &mut fresh.rows,
            &mut fresh.count,
        );
        if rc != 0
            || !cbm_pipeline_semantic_manifests_equal(
                baseline,
                baseline_count,
                fresh.rows,
                fresh.count,
            )
        {
            const LOG_WARN: c_int = 2; // CBM_LOG_WARN
            cbm_log(
                LOG_WARN,
                c"delta.abort".as_ptr(),
                c"reason".as_ptr(),
                c"semantic_inputs_changed".as_ptr(),
                ptr::null::<c_char>(),
            );
            return if rc == ops.discover_limit {
                ops.resource_limit
            } else {
                ops.abort_preserve_db
            };
        }
        if (ops.cancelled)(pipeline) {
            return ops.abort_preserve_db;
        }

        let surfaces_written = (ops.replace_surfaces)(run, *staging);
        if (ops.cancelled)(pipeline) {
            return ops.abort_preserve_db;
        }
        if !surfaces_written {
            return ops.force_full;
        }
        let project_written = (ops.refresh_project)(pipeline, *staging, project);
        if (ops.cancelled)(pipeline) {
            return ops.abort_preserve_db;
        }
        if !project_written {
            return ops.force_full;
        }

        cbm_store_close(std::mem::take(staging).cast());
        // From here the publisher frees the path and owns stage cleanup. It
        // rechecks cancellation before renaming, including during its writes.
        (ops.install)(run, std::mem::take(stage), fresh.rows, fresh.count)
    }
}
