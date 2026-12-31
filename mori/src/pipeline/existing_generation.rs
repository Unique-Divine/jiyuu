//! Decide whether an index run can reuse the generation that already exists.

use std::ffi::{c_char, c_int};

#[repr(C)]
struct LiveGeneration {
    _opaque: [u8; 0],
}

type LiveCheck = unsafe extern "C" fn(*mut LiveGeneration) -> bool;

#[repr(C)]
struct LiveGenerationOps {
    current_format: c_int,
    exists: LiveCheck,
    open: LiveCheck,
    intact: LiveCheck,
    format: unsafe extern "C" fn(*mut LiveGeneration) -> c_int,
    exact: LiveCheck,
    close: unsafe extern "C" fn(*mut LiveGeneration),
}

/// Whether the live database already answers this run. Any doubt is `false`,
/// and the run then copies the database and routes on the copy.
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_live_generation_current(
    live: *mut LiveGeneration,
    ops: &LiveGenerationOps,
) -> bool {
    // SAFETY: C lends the generation and its matching callbacks for this call.
    unsafe {
        if !(ops.exists)(live) || !(ops.open)(live) {
            return false;
        }
        let current = (ops.intact)(live)
            && (ops.format)(live) == ops.current_format
            && (ops.exact)(live);
        (ops.close)(live);
        current
    }
}

#[repr(C)]
struct StagedCopy {
    _opaque: [u8; 0],
}

type StagedCheck = unsafe extern "C" fn(*mut StagedCopy) -> bool;

#[repr(C)]
struct StagedOpenOps {
    copy: StagedCheck,
    exists: StagedCheck,
    intact: StagedCheck,
    full: unsafe extern "C" fn(*mut StagedCopy, *const c_char, bool),
}

/// Copy the live database into the stage if that is still due, and say
/// whether the copy can be repaired. Every full rebuild names its reason.
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_staged_generation_open(
    stage: *mut StagedCopy,
    ops: &StagedOpenOps,
    final_existed: bool,
) -> bool {
    // SAFETY: C lends the stage and its matching callbacks for this call.
    // The reasons are static, because C keeps the pointer.
    unsafe {
        if !(ops.copy)(stage) {
            // The placeholder of a first index or a failed copy is not a
            // damaged database, so it gets a reason of its own.
            let reason = if final_existed {
                c"existing_db_backup_failed"
            } else {
                c"no_existing_db"
            };
            (ops.full)(stage, reason.as_ptr(), false);
            return false;
        }
        if !(ops.exists)(stage) {
            return false;
        }
        let intact = (ops.intact)(stage);
        if !intact {
            (ops.full)(stage, c"invalid_existing_db".as_ptr(), true);
        }
        intact
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    const CURRENT: c_int = 9;

    #[derive(Default)]
    struct Trace {
        calls: Vec<String>,
        /// The callback that answers no.
        refuses: &'static str,
        format: c_int,
    }

    /// Record one call. The answer is yes unless the test refuses it.
    ///
    /// # Safety
    /// `run` points to a live [`Trace`] that nothing else borrows.
    unsafe fn answer<T>(run: *mut T, call: &str) -> bool {
        // SAFETY: the caller upholds it.
        let trace = unsafe { &mut *run.cast::<Trace>() };
        trace.calls.push(call.to_owned());
        trace.refuses != call
    }

    macro_rules! checks {
        ($context:ty: $($name:ident => $call:literal),+ $(,)?) => {
            $(unsafe extern "C" fn $name(run: *mut $context) -> bool {
                // SAFETY: the test lends a live trace.
                unsafe { answer(run, $call) }
            })+
        };
    }
    checks!(LiveGeneration:
        live_exists => "exists",
        live_open => "open",
        live_intact => "intact",
        live_exact => "exact",
    );
    checks!(StagedCopy:
        staged_copy => "copy",
        staged_exists => "exists",
        staged_intact => "intact",
    );

    unsafe extern "C" fn live_format(run: *mut LiveGeneration) -> c_int {
        // SAFETY: the test lends a live trace.
        unsafe {
            answer(run, "format");
            (*run.cast::<Trace>()).format
        }
    }

    unsafe extern "C" fn live_close(run: *mut LiveGeneration) {
        // SAFETY: the test lends a live trace.
        unsafe { answer(run, "close") };
    }

    unsafe extern "C" fn staged_full(
        run: *mut StagedCopy,
        reason: *const c_char,
        warn: bool,
    ) {
        // SAFETY: the test lends a live trace and the reason is terminated.
        unsafe {
            let reason = CStr::from_ptr(reason).to_str().unwrap();
            answer(run, &format!("full {reason} {warn}"));
        }
    }

    #[test]
    fn a_doubtful_live_generation_is_closed_and_not_reused() {
        const OPS: LiveGenerationOps = LiveGenerationOps {
            current_format: CURRENT,
            exists: live_exists,
            open: live_open,
            intact: live_intact,
            format: live_format,
            exact: live_exact,
            close: live_close,
        };
        for (refuses, format, current, calls) in [
            ("", CURRENT, true, "exists,open,intact,format,exact,close"),
            ("exists", CURRENT, false, "exists"),
            ("open", CURRENT, false, "exists,open"),
            ("intact", CURRENT, false, "exists,open,intact,close"),
            ("", CURRENT - 1, false, "exists,open,intact,format,close"),
            (
                "exact",
                CURRENT,
                false,
                "exists,open,intact,format,exact,close",
            ),
        ] {
            let mut trace = Trace {
                refuses,
                format,
                ..Trace::default()
            };
            let live = (&raw mut trace).cast();
            // SAFETY: the trace outlives the call and matches the callbacks.
            let answered =
                unsafe { cbm_rust_live_generation_current(live, &OPS) };
            assert_eq!(answered, current);
            assert_eq!(trace.calls.join(","), calls);
        }
    }

    #[test]
    fn an_unusable_staged_copy_names_its_reason() {
        const OPS: StagedOpenOps = StagedOpenOps {
            copy: staged_copy,
            exists: staged_exists,
            intact: staged_intact,
            full: staged_full,
        };
        for (refuses, final_existed, usable, calls) in [
            ("", true, true, "copy,exists,intact"),
            ("copy", false, false, "copy,full no_existing_db false"),
            (
                "copy",
                true,
                false,
                "copy,full existing_db_backup_failed false",
            ),
            ("exists", true, false, "copy,exists"),
            (
                "intact",
                true,
                false,
                "copy,exists,intact,full invalid_existing_db true",
            ),
        ] {
            let mut trace = Trace {
                refuses,
                ..Trace::default()
            };
            let stage = (&raw mut trace).cast();
            // SAFETY: the trace outlives the call and matches the callbacks.
            let opened = unsafe {
                cbm_rust_staged_generation_open(stage, &OPS, final_existed)
            };
            assert_eq!(opened, usable);
            assert_eq!(trace.calls.join(","), calls);
        }
    }
}
