//! Decide which paths absent from discovery can be purged from the index.

use std::ffi::c_int;

#[repr(C)]
struct AbsentFiles {
    _opaque: [u8; 0],
}

type Check = unsafe extern "C" fn(*const AbsentFiles, c_int) -> bool;
type Append = unsafe extern "C" fn(*mut AbsentFiles, c_int) -> bool;

#[repr(C)]
struct Ops {
    no_entry: c_int,
    not_directory: c_int,
    is_virtual: Check,
    is_discovered: Check,
    probe: unsafe extern "C" fn(*const AbsentFiles, c_int) -> c_int,
    warn_uncertain: unsafe extern "C" fn(*const AbsentFiles, c_int, c_int),
    push_skipped: Append,
    push_deleted: Append,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_incremental_classify_absent(
    run: *mut AbsentFiles,
    count: c_int,
    ops: &Ops,
) -> bool {
    for index in 0..count {
        // SAFETY: Native code owns the inputs and output arrays through this
        // call. The callbacks use a valid stored-row index and borrow the run
        // one at a time.
        unsafe {
            if (ops.is_virtual)(run, index) || (ops.is_discovered)(run, index) {
                continue;
            }
            let error = (ops.probe)(run, index);
            let appended = if error == ops.no_entry || error == ops.not_directory
            {
                (ops.push_deleted)(run, index)
            } else {
                if error != 0 {
                    (ops.warn_uncertain)(run, index, error);
                }
                (ops.push_skipped)(run, index)
            };
            if !appended {
                return false;
            }
        }
    }
    true
}
