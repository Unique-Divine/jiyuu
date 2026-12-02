//! Schedule sequential extraction while native passes own their resources.

use std::ffi::c_int;

#[repr(C)]
struct SequentialRun {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Ops {
    abort_preserve_db: c_int,
    not_found: c_int,
    prepare: unsafe extern "C" fn(*mut SequentialRun),
    pass: unsafe extern "C" fn(*mut SequentialRun, c_int) -> c_int,
    cancelled: unsafe extern "C" fn(*mut SequentialRun) -> bool,
    finish: unsafe extern "C" fn(*mut SequentialRun, c_int),
}

// The native pass table uses these indices.
#[repr(i32)]
enum SequentialPass {
    Definitions,
    K8s,
    CrossLsp,
    Calls,
    Usages,
    Semantic,
    DocLinks,
}

impl SequentialPass {
    fn optional(&self) -> bool {
        // Doc-link failure is recorded for publication but does not fail an index.
        matches!(self, Self::K8s | Self::CrossLsp | Self::DocLinks)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_sequential_run(
    run: *mut SequentialRun,
    ops: *const Ops,
) -> c_int {
    // SAFETY: C lends the context and operation table for this synchronous call.
    // finish releases cache, registries and the calling thread's parser.
    unsafe {
        let ops = &*ops;
        (ops.prepare)(run);
        let mut status = 0;
        use SequentialPass::*;
        for pass in [
            Definitions,
            K8s,
            CrossLsp,
            Calls,
            Usages,
            Semantic,
            DocLinks,
        ] {
            let optional = pass.optional();
            let rc = (ops.pass)(run, pass as c_int);
            if rc == ops.abort_preserve_db {
                status = rc;
                break;
            }
            if (ops.cancelled)(run) {
                status = ops.not_found;
                break;
            }
            if !optional && rc != 0 {
                status = rc;
                break;
            }
        }
        (ops.finish)(run, status);
        status
    }
}
