//! Write and install the private database shared by full and closure indexing.

use std::ffi::{c_char, c_int};

#[cfg(feature = "native-engine-abi")]
use std::ffi::c_void;

#[cfg(feature = "native-engine-abi")]
#[repr(C)]
struct FullStageAdmissionOps {
    valid: unsafe extern "C" fn(*mut c_void) -> bool,
    cancelled: unsafe extern "C" fn(*mut c_void) -> bool,
    mint: unsafe extern "C" fn(*mut c_void) -> *mut c_char,
    dump: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
    fault_after_dump: unsafe extern "C" fn(*mut c_void) -> bool,
    discard: unsafe extern "C" fn(*mut c_void, *mut c_char),
    publish: unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_int,
}

#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_full_stage_admission(
    run: *mut c_void,
    ops: &FullStageAdmissionOps,
    persist_failed: c_int,
    abort_preserve_db: c_int,
) -> c_int {
    // SAFETY: C lends the run and operations. A minted stage must be consumed
    // exactly once by discard or by the writer.
    unsafe {
        if !(ops.valid)(run) {
            return persist_failed;
        }
        if (ops.cancelled)(run) {
            return abort_preserve_db;
        }
        let stage = (ops.mint)(run);
        if stage.is_null() {
            return persist_failed;
        }
        if !(ops.dump)(run, stage) || (ops.fault_after_dump)(run) {
            (ops.discard)(run, stage);
            return persist_failed;
        }
        if (ops.cancelled)(run) {
            (ops.discard)(run, stage);
            return abort_preserve_db;
        }
        (ops.publish)(run, stage)
    }
}

#[repr(C)]
struct StageWrite {
    _opaque: [u8; 0],
}

type WriteOp = unsafe extern "C" fn(*mut StageWrite) -> bool;

#[repr(C)]
struct WriteOps {
    hashes: WriteOp,
    surfaces: WriteOp,
    doc_candidates: WriteOp,
    format: WriteOp,
    coverage: WriteOp,
    doc_links: WriteOp,
    fts: unsafe extern "C" fn(*mut StageWrite, bool) -> bool,
    advance: WriteOp,
    integrity: WriteOp,
    seal: WriteOp,
    mark: unsafe extern "C" fn(*mut StageWrite, *const c_char),
}

unsafe fn write_stage(
    run: *mut StageWrite,
    ops: &WriteOps,
    surfaces_in_place: bool,
    doc_candidates_in_place: bool,
    full_build: bool,
) -> bool {
    // SAFETY: C lends the stage and its matching callbacks for this call.
    unsafe {
        let mut ok = (ops.hashes)(run)
            && (surfaces_in_place || (ops.surfaces)(run))
            && (doc_candidates_in_place || (ops.doc_candidates)(run))
            && (ops.format)(run);
        (ops.mark)(run, c"writes".as_ptr());
        // Preserve the attempted coverage write even if an earlier write failed.
        ok = (ops.coverage)(run) && ok;
        (ops.mark)(run, c"coverage_replace".as_ptr());
        ok = ok && (ops.doc_links)(run);
        (ops.mark)(run, c"doc_links".as_ptr());
        ok = ok && (ops.fts)(run, full_build);
        (ops.mark)(run, c"fts".as_ptr());

        ok = ok && (ops.advance)(run);
        (ops.mark)(run, c"generation".as_ptr());
        ok = ok && (ops.integrity)(run);
        (ops.mark)(run, c"integrity".as_ptr());
        ok = ok && (ops.seal)(run);
        (ops.mark)(run, c"seal".as_ptr());
        ok
    }
}

const STORE_OK: c_int = 0;
const STORE_ERR: c_int = -1;
const STORE_NOT_FOUND: c_int = -2;
const STORE_CANCELLED: c_int = -3;

type StoreOp = unsafe extern "C" fn(*mut StageWrite) -> c_int;
type NoteOp = unsafe extern "C" fn(*mut StageWrite);

#[repr(C)]
struct FtsOps {
    rebuild: StoreOp,
    begin: StoreOp,
    refresh: StoreOp,
    commit: StoreOp,
    rollback: NoteOp,
    unavailable: NoteOp,
    failed: unsafe extern "C" fn(*mut StageWrite, *const c_char),
}

/// Bring full-text search up to date and return a store status. Closure
/// repair refreshes its own rows in a transaction. A build without FTS5 still
/// publishes, and a cancelled refresh is not logged as a failure.
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_stage_write_fts(
    run: *mut StageWrite,
    ops: &FtsOps,
    full_build: bool,
) -> c_int {
    // SAFETY: C lends the stage and its matching callbacks for this call.
    unsafe {
        if full_build {
            return match (ops.rebuild)(run) {
                STORE_OK => STORE_OK,
                _ => STORE_ERR,
            };
        }
        let begun = (ops.begin)(run);
        let (phase, status) = if begun != STORE_OK {
            (c"begin", begun)
        } else {
            match (ops.refresh)(run) {
                STORE_OK => (c"commit", (ops.commit)(run)),
                STORE_NOT_FOUND => {
                    (ops.unavailable)(run);
                    (c"commit", (ops.commit)(run))
                }
                status => (c"refresh", status),
            }
        };
        if status == STORE_OK {
            return STORE_OK;
        }
        if status != STORE_CANCELLED {
            // Rollback may replace the store error that this reports.
            (ops.failed)(run, phase.as_ptr());
        }
        if begun == STORE_OK {
            (ops.rollback)(run);
        }
        status
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DocLinkRow {
    rel_path: *const c_char,
    line: c_int,
    syntax: *const c_char,
    raw: *const c_char,
    reason: *const c_char,
}

type ReplaceDocLinks =
    unsafe extern "C" fn(*mut StageWrite, *const DocLinkRow, c_int) -> bool;

/// Write the unresolved documentation links. A failed layer adds one row that
/// says so, because an empty table would read as "no unresolved links".
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_stage_write_doc_links(
    run: *mut StageWrite,
    rows: *const DocLinkRow,
    count: c_int,
    layer_failed: bool,
    replace: ReplaceDocLinks,
) -> bool {
    if !layer_failed {
        // SAFETY: C lends the stage, its rows and the matching callback.
        return unsafe { replace(run, rows, count) };
    }
    let found = usize::try_from(count).unwrap_or(0);
    let mut marked = Vec::new();
    if marked.try_reserve_exact(found + 1).is_err() {
        return false;
    }
    if found > 0 {
        // SAFETY: C lends `count` rows. The copies borrow the same strings.
        marked.extend_from_slice(unsafe {
            std::slice::from_raw_parts(rows, found)
        });
    }
    marked.push(DocLinkRow {
        rel_path: c"".as_ptr(),
        line: 0,
        syntax: c"".as_ptr(),
        raw: c"doc-link layer failed".as_ptr(),
        reason: c"error".as_ptr(),
    });
    let Ok(count) = c_int::try_from(marked.len()) else {
        return false;
    };
    // SAFETY: the rows live until this synchronous call returns.
    unsafe { replace(run, marked.as_ptr(), count) }
}

#[repr(C)]
struct PublishOps {
    open: unsafe extern "C" fn(*mut StageWrite) -> bool,
    write: WriteOps,
    close: NoteOp,
    cancelled: unsafe extern "C" fn(*mut StageWrite) -> bool,
    finalize: StoreOp,
    discard: NoteOp,
}

/// Fill a private stage and install it. Finalization takes over the stage
/// file, so only a stage that was not filled is discarded here.
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_stage_publish(
    run: *mut StageWrite,
    ops: &PublishOps,
    surfaces_in_place: bool,
    doc_candidates_in_place: bool,
    full_build: bool,
    abort_preserve_db: c_int,
    persist_failed: c_int,
) -> c_int {
    // SAFETY: C lends the stage and its matching callbacks for this call.
    unsafe {
        if (ops.open)(run) {
            let written = write_stage(
                run,
                &ops.write,
                surfaces_in_place,
                doc_candidates_in_place,
                full_build,
            );
            (ops.close)(run);
            if written {
                return (ops.finalize)(run);
            }
        }
        (ops.discard)(run);
        if (ops.cancelled)(run) {
            abort_preserve_db
        } else {
            persist_failed
        }
    }
}

#[repr(C)]
struct StageFinalize {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn cbm_stage_install_remove_sidecars(run: *mut StageFinalize) -> bool;
    fn cbm_stage_install_cancelled(run: *mut StageFinalize) -> bool;
    fn cbm_stage_install_clean_destination_sidecars(
        run: *mut StageFinalize,
    ) -> bool;
    fn cbm_stage_install_prepare_destination(run: *mut StageFinalize) -> bool;
    fn cbm_stage_install_rollback(run: *mut StageFinalize) -> bool;
    fn cbm_stage_install_rename(run: *mut StageFinalize) -> bool;
    fn cbm_stage_install_release(run: *mut StageFinalize);
    fn cbm_stage_install_discard(run: *mut StageFinalize);
}

#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_stage_finalize(
    run: *mut StageFinalize,
    destination_known_healthy: bool,
    abort_preserve_db: c_int,
    persist_failed: c_int,
) -> c_int {
    // SAFETY: The caller lends a live native context for the closed stage and
    // retains ownership of the paths. Preparation owns recovery from its own
    // errors. Every exit either discards the stage or releases its lock.
    unsafe {
        let status = if !cbm_stage_install_remove_sidecars(run) {
            persist_failed
        } else if cbm_stage_install_cancelled(run) {
            abort_preserve_db
        } else if !prepare_destination(run, destination_known_healthy) {
            persist_failed
        } else if cbm_stage_install_cancelled(run) {
            if cbm_stage_install_rollback(run) {
                abort_preserve_db
            } else {
                persist_failed
            }
        } else if cbm_stage_install_rename(run) {
            cbm_stage_install_release(run);
            return 0;
        } else {
            cbm_stage_install_rollback(run);
            persist_failed
        };
        cbm_stage_install_discard(run);
        status
    }
}

unsafe fn prepare_destination(
    run: *mut StageFinalize,
    destination_known_healthy: bool,
) -> bool {
    // SAFETY: This step uses the same native context as finalization.
    unsafe {
        if destination_known_healthy {
            // A successful delta clone and patch already checked the database.
            cbm_stage_install_clean_destination_sidecars(run)
        } else {
            cbm_stage_install_prepare_destination(run)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct WriteTrace {
        calls: Vec<&'static str>,
        fail_at: &'static str,
    }

    macro_rules! write_actions {
        ($($action:ident),+ $(,)?) => {
            $(unsafe extern "C" fn $action(run: *mut StageWrite) -> bool {
                // SAFETY: the test lends this live trace for the driver call.
                let trace = unsafe { &mut *run.cast::<WriteTrace>() };
                trace.calls.push(stringify!($action));
                trace.fail_at != stringify!($action)
            })+
        }
    }

    write_actions!(
        hashes,
        surfaces,
        doc_candidates,
        format,
        coverage,
        doc_links,
        fts_full,
        fts_closure,
        advance,
        integrity,
        seal,
    );

    unsafe extern "C" fn fts(run: *mut StageWrite, full_build: bool) -> bool {
        // SAFETY: both callbacks borrow the same live trace as the caller.
        unsafe {
            if full_build {
                fts_full(run)
            } else {
                fts_closure(run)
            }
        }
    }

    unsafe extern "C" fn ignore_mark(_: *mut StageWrite, _: *const c_char) {}

    const WRITE_OPS: WriteOps = WriteOps {
        hashes,
        surfaces,
        doc_candidates,
        format,
        coverage,
        doc_links,
        fts,
        advance,
        integrity,
        seal,
        mark: ignore_mark,
    };

    #[test]
    fn writes_full_and_closure_metadata_before_sealing() {
        for (surfaces_in_place, doc_candidates_in_place, full_build, expected) in [
            (
                false,
                false,
                true,
                &[
                    "hashes",
                    "surfaces",
                    "doc_candidates",
                    "format",
                    "coverage",
                    "doc_links",
                    "fts_full",
                    "advance",
                    "integrity",
                    "seal",
                ][..],
            ),
            (
                true,
                true,
                false,
                &[
                    "hashes",
                    "format",
                    "coverage",
                    "doc_links",
                    "fts_closure",
                    "advance",
                    "integrity",
                    "seal",
                ],
            ),
            (
                true,
                false,
                false,
                &[
                    "hashes",
                    "doc_candidates",
                    "format",
                    "coverage",
                    "doc_links",
                    "fts_closure",
                    "advance",
                    "integrity",
                    "seal",
                ],
            ),
        ] {
            let mut trace = WriteTrace {
                calls: Vec::new(),
                fail_at: "",
            };
            // SAFETY: the driver and mocks borrow the live trace exclusively.
            assert!(unsafe {
                write_stage(
                    (&raw mut trace).cast(),
                    &WRITE_OPS,
                    surfaces_in_place,
                    doc_candidates_in_place,
                    full_build,
                )
            });
            assert_eq!(trace.calls, expected);
        }
    }

    #[test]
    fn any_write_failure_prevents_success() {
        let cases: &[(&str, &[&str])] = &[
            ("hashes", &["hashes", "coverage"]),
            (
                "coverage",
                &["hashes", "surfaces", "doc_candidates", "format", "coverage"],
            ),
            (
                "fts_full",
                &[
                    "hashes",
                    "surfaces",
                    "doc_candidates",
                    "format",
                    "coverage",
                    "doc_links",
                    "fts_full",
                ],
            ),
        ];
        for (fail_at, expected) in cases {
            let mut trace = WriteTrace {
                calls: Vec::new(),
                fail_at,
            };
            // SAFETY: the driver and mocks borrow the live trace exclusively.
            assert!(!unsafe {
                write_stage(
                    (&raw mut trace).cast(),
                    &WRITE_OPS,
                    false,
                    false,
                    true,
                )
            });
            assert_eq!(&trace.calls, expected);
        }
        for (fail_at, last_call) in [
            ("surfaces", "coverage"),
            ("doc_candidates", "coverage"),
            ("format", "coverage"),
            ("doc_links", "doc_links"),
            ("advance", "advance"),
            ("integrity", "integrity"),
            ("seal", "seal"),
        ] {
            let mut trace = WriteTrace {
                calls: Vec::new(),
                fail_at,
            };
            // SAFETY: the driver and mocks borrow the live trace exclusively.
            assert!(!unsafe {
                write_stage(
                    (&raw mut trace).cast(),
                    &WRITE_OPS,
                    false,
                    false,
                    true,
                )
            });
            assert_eq!(trace.calls.last(), Some(&last_call));
        }
    }

    #[test]
    fn closure_refresh_runs_only_after_metadata_succeeds() {
        for (fail_at, last_call) in
            [("doc_links", "doc_links"), ("fts_closure", "fts_closure")]
        {
            let mut trace = WriteTrace {
                calls: Vec::new(),
                fail_at,
            };
            // SAFETY: the driver and mocks borrow the live trace exclusively.
            assert!(!unsafe {
                write_stage(
                    (&raw mut trace).cast(),
                    &WRITE_OPS,
                    true,
                    true,
                    false,
                )
            });
            assert_eq!(trace.calls.last(), Some(&last_call));
        }
    }
}

// Pure Rust tests lend an opaque trace to the production driver and define
// its native symbols. The linked build exercises the real leaves in C tests.
#[cfg(all(test, not(feature = "native-engine-abi")))]
mod finalize_tests {
    use super::*;

    #[derive(Default)]
    struct FinalizeTrace {
        calls: Vec<&'static str>,
        cancel_at: Option<&'static str>,
        fail_at: &'static str,
        rollback_fails: bool,
        prepared: bool,
    }

    fn finalize_step(run: *mut StageFinalize, action: &'static str) -> bool {
        // SAFETY: the test lends this live trace for the driver call.
        let trace = unsafe { &mut *run.cast::<FinalizeTrace>() };
        trace.calls.push(action);
        trace.fail_at != action
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_remove_sidecars(
        run: *mut StageFinalize,
    ) -> bool {
        finalize_step(run, "sidecars")
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_cancelled(
        run: *mut StageFinalize,
    ) -> bool {
        // SAFETY: the test lends this live trace for the driver call.
        let trace = unsafe { &mut *run.cast::<FinalizeTrace>() };
        let step = if trace.prepared {
            "late_cancel"
        } else {
            "early_cancel"
        };
        trace.calls.push(step);
        trace.cancel_at == Some(step)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_prepare_destination(
        run: *mut StageFinalize,
    ) -> bool {
        finish_prepare(run, "prepare")
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_clean_destination_sidecars(
        run: *mut StageFinalize,
    ) -> bool {
        finish_prepare(run, "clean_destination")
    }

    fn finish_prepare(run: *mut StageFinalize, action: &'static str) -> bool {
        if !finalize_step(run, action) {
            return false;
        }
        // SAFETY: the test lends this live trace for the driver call.
        unsafe { (*run.cast::<FinalizeTrace>()).prepared = true };
        true
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_rollback(
        run: *mut StageFinalize,
    ) -> bool {
        finalize_step(run, "rollback");
        // SAFETY: the test lends this live trace for the driver call.
        unsafe { !(*run.cast::<FinalizeTrace>()).rollback_fails }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_rename(
        run: *mut StageFinalize,
    ) -> bool {
        finalize_step(run, "rename")
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_release(run: *mut StageFinalize) {
        finalize_step(run, "release");
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_stage_install_discard(run: *mut StageFinalize) {
        finalize_step(run, "discard");
    }

    const ABORT: c_int = -7;
    const PERSIST: c_int = -8;

    #[test]
    fn finalization_rolls_back_only_after_destination_preparation() {
        let cases: &[(_, _, _, _, &[&str])] = &[
            ("sidecars", None, false, PERSIST, &["sidecars", "discard"]),
            (
                "",
                Some("early_cancel"),
                false,
                ABORT,
                &["sidecars", "early_cancel", "discard"],
            ),
            (
                "prepare",
                None,
                false,
                PERSIST,
                &["sidecars", "early_cancel", "prepare", "discard"],
            ),
            (
                "",
                Some("late_cancel"),
                false,
                ABORT,
                &[
                    "sidecars",
                    "early_cancel",
                    "prepare",
                    "late_cancel",
                    "rollback",
                    "discard",
                ],
            ),
            (
                "",
                Some("late_cancel"),
                true,
                PERSIST,
                &[
                    "sidecars",
                    "early_cancel",
                    "prepare",
                    "late_cancel",
                    "rollback",
                    "discard",
                ],
            ),
            (
                "rename",
                None,
                false,
                PERSIST,
                &[
                    "sidecars",
                    "early_cancel",
                    "prepare",
                    "late_cancel",
                    "rename",
                    "rollback",
                    "discard",
                ],
            ),
            (
                "rename",
                None,
                true,
                PERSIST,
                &[
                    "sidecars",
                    "early_cancel",
                    "prepare",
                    "late_cancel",
                    "rename",
                    "rollback",
                    "discard",
                ],
            ),
            (
                "",
                None,
                false,
                0,
                &[
                    "sidecars",
                    "early_cancel",
                    "prepare",
                    "late_cancel",
                    "rename",
                    "release",
                ],
            ),
        ];
        for &(fail_at, cancel_at, rollback_fails, status, calls) in cases {
            let mut trace = FinalizeTrace {
                fail_at,
                cancel_at,
                rollback_fails,
                ..Default::default()
            };
            // SAFETY: the driver and mocks borrow the live trace exclusively.
            assert_eq!(
                unsafe {
                    cbm_rust_stage_finalize(
                        (&raw mut trace).cast(),
                        false,
                        ABORT,
                        PERSIST,
                    )
                },
                status
            );
            assert_eq!(trace.calls, calls);
        }
    }

    #[test]
    fn known_healthy_destination_only_cleans_sidecars() {
        let mut trace = FinalizeTrace::default();
        // SAFETY: the driver and mocks borrow the live trace exclusively.
        let result = unsafe {
            cbm_rust_stage_finalize(
                (&raw mut trace).cast(),
                true,
                ABORT,
                PERSIST,
            )
        };
        assert_eq!(result, 0);
        assert_eq!(
            trace.calls,
            [
                "sidecars",
                "early_cancel",
                "clean_destination",
                "late_cancel",
                "rename",
                "release",
            ],
        );
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    use std::ffi::CStr;

    #[derive(Default)]
    struct Trace {
        calls: Vec<String>,
        begin: c_int,
        refresh: c_int,
        commit: c_int,
        rebuild: c_int,
        finalized: c_int,
        open: bool,
        written: bool,
        cancelled: bool,
    }

    impl Trace {
        fn run(&mut self) -> *mut StageWrite {
            std::ptr::from_mut(self).cast()
        }
    }

    /// Record one call and lend the trace back for its scripted result.
    ///
    /// # Safety
    /// `run` comes from [`Trace::run`], and that trace is still live.
    unsafe fn record<'a>(run: *mut StageWrite, call: &str) -> &'a mut Trace {
        // SAFETY: the caller upholds it. Callbacks run one at a time.
        let trace = unsafe { &mut *run.cast::<Trace>() };
        trace.calls.push(call.to_owned());
        trace
    }

    macro_rules! scripted {
        ($($name:ident -> $field:ident: $result:ty),+ $(,)?) => {
            $(unsafe extern "C" fn $name(run: *mut StageWrite) -> $result {
                // SAFETY: the test lends a live trace.
                unsafe { record(run, stringify!($name)) }.$field
            })+
        };
    }
    macro_rules! noted {
        ($($name:ident),+ $(,)?) => {
            $(unsafe extern "C" fn $name(run: *mut StageWrite) {
                // SAFETY: the test lends a live trace.
                unsafe { record(run, stringify!($name)) };
            })+
        };
    }
    scripted!(
        rebuild -> rebuild: c_int,
        begin -> begin: c_int,
        refresh -> refresh: c_int,
        commit -> commit: c_int,
        finalize -> finalized: c_int,
        open -> open: bool,
        write -> written: bool,
        cancelled -> cancelled: bool,
    );
    noted!(rollback, unavailable, close, discard);

    unsafe extern "C" fn failed(run: *mut StageWrite, phase: *const c_char) {
        // SAFETY: the test lends a live trace and the phase is terminated.
        unsafe {
            let phase = CStr::from_ptr(phase).to_str().unwrap();
            record(run, &format!("failed {phase}"));
        }
    }

    unsafe extern "C" fn write_fts(run: *mut StageWrite, _: bool) -> bool {
        // SAFETY: the caller lends the same live trace.
        unsafe { write(run) }
    }

    unsafe extern "C" fn mark(_: *mut StageWrite, _: *const c_char) {}

    #[test]
    fn search_refresh_reports_before_it_rolls_back() {
        const OPS: FtsOps = FtsOps {
            rebuild,
            begin,
            refresh,
            commit,
            rollback,
            unavailable,
            failed,
        };
        let (ok, err) = (STORE_OK, STORE_ERR);
        for (full, statuses, expected, calls) in [
            (true, [ok, ok, ok, ok], ok, "rebuild"),
            (true, [ok, ok, ok, STORE_CANCELLED], err, "rebuild"),
            (false, [ok, ok, ok, ok], ok, "begin,refresh,commit"),
            (false, [err, ok, ok, ok], err, "begin,failed begin"),
            (
                false,
                [ok, err, ok, ok],
                err,
                "begin,refresh,failed refresh,rollback",
            ),
            (
                false,
                [ok, STORE_CANCELLED, ok, ok],
                STORE_CANCELLED,
                "begin,refresh,rollback",
            ),
            (
                false,
                [ok, STORE_NOT_FOUND, ok, ok],
                ok,
                "begin,refresh,unavailable,commit",
            ),
            (
                false,
                [ok, ok, err, ok],
                err,
                "begin,refresh,commit,failed commit,rollback",
            ),
            // Only the refresh may miss the search table.
            (
                false,
                [STORE_NOT_FOUND, ok, ok, ok],
                STORE_NOT_FOUND,
                "begin,failed begin",
            ),
            (
                false,
                [ok, STORE_NOT_FOUND, err, ok],
                err,
                "begin,refresh,unavailable,commit,failed commit,rollback",
            ),
            // A cancelled step is not reported as a failure.
            (
                false,
                [STORE_CANCELLED, ok, ok, ok],
                STORE_CANCELLED,
                "begin",
            ),
            (
                false,
                [ok, ok, STORE_CANCELLED, ok],
                STORE_CANCELLED,
                "begin,refresh,commit,rollback",
            ),
        ] {
            let [begin, refresh, commit, rebuild] = statuses;
            let mut trace = Trace {
                begin,
                refresh,
                commit,
                rebuild,
                ..Trace::default()
            };
            // SAFETY: the trace outlives the call and matches the callbacks.
            let status =
                unsafe { cbm_rust_stage_write_fts(trace.run(), &OPS, full) };
            assert_eq!(
                (status, trace.calls.join(",").as_str()),
                (expected, calls)
            );
        }
    }

    unsafe extern "C" fn replace(
        run: *mut StageWrite,
        rows: *const DocLinkRow,
        count: c_int,
    ) -> bool {
        for i in 0..usize::try_from(count).unwrap() {
            // SAFETY: the driver lends `count` rows of terminated strings.
            unsafe {
                let row = *rows.add(i);
                let [path, syntax, raw, reason] =
                    [row.rel_path, row.syntax, row.raw, row.reason]
                        .map(|text| CStr::from_ptr(text).to_str().unwrap());
                let line = row.line;
                record(run, &format!("{path}:{line}:{syntax}:{raw}:{reason}"));
            }
        }
        // SAFETY: the test lends a live trace.
        unsafe { (*run.cast::<Trace>()).written }
    }

    #[test]
    fn failed_link_layer_adds_one_row_after_the_found_rows() {
        let row = |rel_path: &'static CStr, line| DocLinkRow {
            rel_path: rel_path.as_ptr(),
            line,
            syntax: c"go".as_ptr(),
            raw: c"b.T".as_ptr(),
            reason: c"missing".as_ptr(),
        };
        let rows = [row(c"a.go", 3), row(c"b.go", 4)];
        let found = ["a.go:3:go:b.T:missing", "b.go:4:go:b.T:missing"];
        let marker = ":0::doc-link layer failed:error";
        for (count, layer_failed) in [
            (0, false),
            (1, false),
            (2, false),
            (0, true),
            (1, true),
            (2, true),
        ] {
            let mut expected = found[..count].to_vec();
            if layer_failed {
                expected.push(marker);
            }
            for written in [false, true] {
                let mut trace = Trace {
                    written,
                    ..Trace::default()
                };
                let lent = if count == 0 {
                    std::ptr::null()
                } else {
                    rows.as_ptr()
                };
                // SAFETY: the trace and the rows outlive the call.
                let stored = unsafe {
                    cbm_rust_stage_write_doc_links(
                        trace.run(),
                        lent,
                        count as c_int,
                        layer_failed,
                        replace,
                    )
                };
                assert_eq!(stored, written);
                assert_eq!(trace.calls, expected);
            }
        }
    }

    #[test]
    fn only_a_filled_stage_is_installed() {
        const OPS: PublishOps = PublishOps {
            open,
            write: WriteOps {
                hashes: write,
                surfaces: write,
                doc_candidates: write,
                format: write,
                coverage: write,
                doc_links: write,
                fts: write_fts,
                advance: write,
                integrity: write,
                seal: write,
                mark,
            },
            close,
            cancelled,
            finalize,
            discard,
        };
        const PRESERVE: c_int = 7;
        const FAILED: c_int = 8;
        for (open, written, cancelled, expected, calls) in [
            (true, true, false, 5, "open,close,finalize"),
            (true, false, false, FAILED, "open,close,discard,cancelled"),
            (true, false, true, PRESERVE, "open,close,discard,cancelled"),
            (false, true, false, FAILED, "open,discard,cancelled"),
            (false, true, true, PRESERVE, "open,discard,cancelled"),
        ] {
            let mut trace = Trace {
                open,
                written,
                cancelled,
                finalized: 5,
                ..Trace::default()
            };
            // SAFETY: the trace outlives the call and matches the callbacks.
            let status = unsafe {
                cbm_rust_stage_publish(
                    trace.run(),
                    &OPS,
                    false,
                    false,
                    true,
                    PRESERVE,
                    FAILED,
                )
            };
            trace.calls.retain(|call| call != "write");
            assert_eq!(
                (status, trace.calls.join(",").as_str()),
                (expected, calls)
            );
        }
    }
}
