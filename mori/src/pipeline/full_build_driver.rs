//! Schedule the full build while C owns the graph, passes, and stage.

#[cfg(feature = "native-engine-abi")]
use std::ffi::c_char;
use std::ffi::c_int;

#[repr(C)]
struct FullBuild {
    _opaque: [u8; 0],
}

type StatusOp = unsafe extern "C" fn(*mut FullBuild) -> c_int;
type ExtractOp = unsafe extern "C" fn(*mut FullBuild, c_int, bool) -> c_int;
type Action = unsafe extern "C" fn(*mut FullBuild);

#[repr(C)]
struct Ops {
    not_found: c_int,
    abort_preserve: c_int,
    structure: StatusOp,
    workers: StatusOp,
    observe_frozen_workers: unsafe extern "C" fn(*mut FullBuild, c_int),
    extract: ExtractOp,
    tests: StatusOp,
    history: StatusOp,
    cancelled: StatusOp,
    predump: Action,
    inject_predump_cancel: Action,
    stage_write: StatusOp,
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct ExtractOps {
    abort_preserve: c_int,
    not_found: c_int,
    extract: ExtractOp,
    cancelled: StatusOp,
    prune_images: Action,
    release_stems: Action,
}

#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_complete_full_extraction(
    ctx: *mut FullBuild,
    workers: c_int,
    parallel: bool,
    ops: &ExtractOps,
) -> c_int {
    // SAFETY: C owns the live build and all pass state for this call.
    unsafe {
        let mut rc = (ops.extract)(ctx, workers, parallel);
        if rc != ops.abort_preserve {
            if (ops.cancelled)(ctx) != 0 {
                rc = ops.not_found;
            } else {
                (ops.prune_images)(ctx);
            }
        }
        (ops.release_stems)(ctx);
        rc
    }
}

fn status(rc: c_int) -> Result<(), c_int> {
    if rc == 0 { Ok(()) } else { Err(rc) }
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct FinalManifestGate {
    _opaque: [u8; 0],
}

#[cfg(feature = "native-engine-abi")]
type ManifestAction = unsafe extern "C" fn(*mut FinalManifestGate);
#[cfg(feature = "native-engine-abi")]
type ManifestCheck = unsafe extern "C" fn(*mut FinalManifestGate) -> bool;

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct FinalManifestOps {
    discover_limit: c_int,
    resource_limit: c_int,
    abort_preserve: c_int,
    before_manifest: ManifestAction,
    build: unsafe extern "C" fn(*mut FinalManifestGate) -> c_int,
    equal_ordinary: ManifestCheck,
    equal_frozen: ManifestCheck,
    mark_frozen_mismatch: ManifestAction,
    report_build_error: ManifestAction,
    report_mismatch: ManifestAction,
    release: ManifestAction,
}

#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_final_manifest_gate(
    run: *mut FinalManifestGate,
    frozen: bool,
    ops: &FinalManifestOps,
) -> c_int {
    // SAFETY: Native code lends the gate context for this call. It owns the
    // manifest and its cleanup. Only a successful build can hand us a
    // manifest to compare and release on mismatch.
    unsafe {
        (ops.before_manifest)(run);
        let rc = (ops.build)(run);
        if rc != 0 {
            (ops.report_build_error)(run);
            return if rc == ops.discover_limit {
                ops.resource_limit
            } else {
                ops.abort_preserve
            };
        }
        let equal = if frozen {
            (ops.equal_frozen)(run)
        } else {
            (ops.equal_ordinary)(run)
        };
        if !equal {
            if frozen {
                (ops.mark_frozen_mismatch)(run);
            }
            (ops.report_mismatch)(run);
            (ops.release)(run);
            return ops.abort_preserve;
        }
    }
    0
}

#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_full_build(
    ctx: *mut FullBuild,
    ops: *const Ops,
    file_count: c_int,
    parallel_threshold: c_int,
    frozen: bool,
) -> c_int {
    // SAFETY: C lends both for this synchronous call. The table's operations
    // accept the same context and retain ownership of all native state.
    let result = unsafe {
        let ops = &*ops;
        (|| {
            status((ops.structure)(ctx))?;
            let workers = if frozen {
                let width = 1;
                (ops.observe_frozen_workers)(ctx, width);
                width
            } else {
                (ops.workers)(ctx)
            };
            status((ops.extract)(
                ctx,
                workers,
                workers > 1 && file_count > parallel_threshold,
            ))?;
            let tests = (ops.tests)(ctx);
            if tests != 0 {
                return Err(if (ops.cancelled)(ctx) != 0 {
                    ops.not_found
                } else {
                    tests
                });
            }
            let history = if (ops.cancelled)(ctx) == 0 {
                (ops.history)(ctx)
            } else {
                0
            };
            if (ops.cancelled)(ctx) != 0 {
                return Err(ops.not_found);
            }
            status(history)?;
            (ops.predump)(ctx);
            (ops.inject_predump_cancel)(ctx);
            if (ops.cancelled)(ctx) != 0 {
                return Err(ops.abort_preserve);
            }
            status((ops.stage_write)(ctx))
        })()
    };
    result.err().unwrap_or(0)
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct PredumpPipeline {
    _opaque: [u8; 0],
}

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct PredumpContext {
    _opaque: [u8; 0],
}

#[cfg(feature = "native-engine-abi")]
type PredumpPass = unsafe extern "C" fn(*mut PredumpContext);

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct PredumpOps {
    cancelled: unsafe extern "C" fn(*const PredumpPipeline) -> c_int,
    doc_candidates_enabled: unsafe extern "C" fn(*const PredumpPipeline) -> bool,
    timed_pass:
        unsafe extern "C" fn(*mut PredumpContext, PredumpPass, *const c_char),
    decorator_tags: PredumpPass,
    configlink: PredumpPass,
    operator_pass: PredumpPass,
    doclinks: PredumpPass,
    route_match: PredumpPass,
    ensemble_routing: PredumpPass,
    similarity: PredumpPass,
    semantic_edges: PredumpPass,
    complexity: PredumpPass,
    importance: PredumpPass,
}

#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_run_predump(
    pipeline: *const PredumpPipeline,
    ctx: *mut PredumpContext,
    fast: bool,
    ops: *const PredumpOps,
) {
    enum Gate {
        EveryMode,
        SkipFast,
        FastDocCandidates,
    }
    use Gate::*;

    // SAFETY: C lends the live pipeline, pass context, and matching callbacks
    // for this synchronous call. Pass names are static C strings.
    unsafe {
        let ops = &*ops;
        let passes = [
            (ops.decorator_tags, c"decorator_tags", EveryMode),
            (ops.configlink, c"configlink", EveryMode),
            (ops.operator_pass, c"operator", EveryMode),
            (ops.doclinks, c"doclinks", EveryMode),
            (ops.route_match, c"route_match", EveryMode),
            (ops.ensemble_routing, c"ensemble_routing", EveryMode),
            (ops.similarity, c"similarity", SkipFast),
            (ops.semantic_edges, c"semantic_edges", FastDocCandidates),
            (ops.complexity, c"complexity", EveryMode),
            // Importance needs the CALLS, USAGE, and TESTS edges already emitted.
            (ops.importance, c"importance", EveryMode),
        ];
        for (pass, name, gate) in passes {
            if (ops.cancelled)(pipeline) != 0 {
                break;
            }
            if !fast
                || match gate {
                    EveryMode => true,
                    SkipFast => false,
                    FastDocCandidates => (ops.doc_candidates_enabled)(pipeline),
                }
            {
                (ops.timed_pass)(ctx, pass, name.as_ptr());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Trace {
        steps: Vec<&'static str>,
        workers: c_int,
        fail_at: &'static str,
    }

    fn step(ctx: *mut FullBuild, name: &'static str) -> c_int {
        // SAFETY: each mock operation receives the same live Trace.
        let trace = unsafe { &mut *ctx.cast::<Trace>() };
        trace.steps.push(name);
        if trace.fail_at == name { -2 } else { 0 }
    }

    unsafe extern "C" fn structure(ctx: *mut FullBuild) -> c_int {
        step(ctx, "structure")
    }
    unsafe extern "C" fn workers(ctx: *mut FullBuild) -> c_int {
        step(ctx, "workers");
        // SAFETY: the caller lent this Trace for the synchronous driver call.
        unsafe { (*ctx.cast::<Trace>()).workers }
    }
    unsafe extern "C" fn observe_frozen_workers(ctx: *mut FullBuild, _: c_int) {
        step(ctx, "frozen");
    }
    unsafe extern "C" fn extract(
        ctx: *mut FullBuild,
        _: c_int,
        parallel: bool,
    ) -> c_int {
        step(ctx, if parallel { "parallel" } else { "sequential" })
    }
    unsafe extern "C" fn tests(ctx: *mut FullBuild) -> c_int {
        step(ctx, "tests")
    }
    unsafe extern "C" fn history(ctx: *mut FullBuild) -> c_int {
        step(ctx, "history")
    }
    unsafe extern "C" fn predump(ctx: *mut FullBuild) {
        step(ctx, "predump");
    }
    unsafe extern "C" fn inject_predump_cancel(ctx: *mut FullBuild) {
        step(ctx, "inject");
    }
    unsafe extern "C" fn cancelled(ctx: *mut FullBuild) -> c_int {
        // SAFETY: the caller lent this Trace for the synchronous driver call.
        let after_injection =
            unsafe { (*ctx.cast::<Trace>()).steps.last() == Some(&"inject") };
        step(ctx, if after_injection { "fence" } else { "cancel" })
    }
    unsafe extern "C" fn stage_write(ctx: *mut FullBuild) -> c_int {
        step(ctx, "stage_write")
    }

    #[test]
    fn orders_full_build_operations_and_stops_at_failures() {
        let ops = Ops {
            not_found: -1,
            abort_preserve: -2,
            structure,
            workers,
            observe_frozen_workers,
            extract,
            tests,
            history,
            cancelled,
            predump,
            inject_predump_cancel,
            stage_write,
        };
        for (files, workers, frozen, selection, extraction) in [
            (50, 2, false, "workers", "sequential"),
            (51, 2, false, "workers", "parallel"),
            (51, 1, false, "workers", "sequential"),
            (65, 8, true, "frozen", "sequential"),
        ] {
            let expected = [
                "structure",
                selection,
                extraction,
                "tests",
                "cancel",
                "history",
                "cancel",
                "predump",
                "inject",
                "fence",
                "stage_write",
            ];
            for fail_at in [
                "",
                "structure",
                extraction,
                "tests",
                "history",
                "fence",
                "stage_write",
            ] {
                let mut trace = Trace {
                    steps: Vec::new(),
                    workers,
                    fail_at,
                };
                // SAFETY: the mock callbacks borrow Trace for the call.
                let rc = unsafe {
                    cbm_rust_full_build(
                        (&raw mut trace).cast(),
                        &ops,
                        files,
                        50,
                        frozen,
                    )
                };
                if let Some(failure) =
                    expected.iter().position(|&op| op == fail_at)
                {
                    assert_eq!(rc, -2);
                    let last_step = if matches!(fail_at, "tests" | "history") {
                        failure + 1
                    } else {
                        failure
                    };
                    assert_eq!(trace.steps, expected[..=last_step]);
                } else {
                    assert_eq!(rc, 0);
                    assert_eq!(trace.steps, expected);
                }
            }
        }
    }
}
