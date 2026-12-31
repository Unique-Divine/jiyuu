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
