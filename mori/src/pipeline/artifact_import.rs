//! The order in which a project's exported index is imported.

use std::ffi::c_int;

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
// Keep the discriminants aligned with cbm_artifact_import_step_t.
enum Step {
    /// Read the description and refuse an index that this version cannot use.
    Describe = 0,
    /// Read the index and decompress it.
    Load = 1,
    /// Write it to a temporary file beside the cache.
    Store = 2,
    /// Open the temporary file, check its pages and give its project the name
    /// that it has here.
    Verify = 3,
    /// Remove the log files of the database that is replaced.
    ClearOld = 4,
    Install = 5,
    /// Remove the temporary file.
    Discard = 6,
    /// Remove the log files of the temporary file.
    Tidy = 7,
    Decision = 8,
    Report = 9,
    Release = 10,
}

/// Run the steps. The first failure ends the import and is its result. The
/// memory of the import is released in every case.
fn import(mut step: impl FnMut(Step) -> c_int) -> c_int {
    let rc = install(&mut step);
    step(Step::Release);
    rc
}

fn install(step: &mut impl FnMut(Step) -> c_int) -> c_int {
    for next in [Step::Describe, Step::Load, Step::Store] {
        let rc = step(next);
        if rc != 0 {
            return rc;
        }
    }
    let mut rc = step(Step::Verify);
    if rc == 0 {
        // The log of the old database would be applied to the new file.
        step(Step::ClearOld);
        rc = step(Step::Install);
    }
    if rc != 0 {
        step(Step::Discard);
        return rc;
    }
    // The index is in place. Nothing after this makes the import fail.
    step(Step::Tidy);
    step(Step::Decision);
    step(Step::Report);
    0
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Step, c_int};
    use std::ffi::c_void;

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_import(
        data: *mut c_void,
        step: unsafe extern "C" fn(*mut c_void, Step) -> c_int,
    ) -> c_int {
        // SAFETY: C lends its state for this call. Each step returns before
        // the next one starts.
        super::import(|next| unsafe { step(data, next) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The steps of an import in which `fault` fails with -7.
    fn trace(fault: Option<Step>) -> (c_int, String) {
        let mut steps = String::new();
        let rc = import(|step| {
            steps.push(b"DLSVCIXTAPR"[step as usize] as char);
            if fault == Some(step) { -7 } else { 0 }
        });
        (rc, steps)
    }

    #[test]
    fn an_index_is_checked_before_the_old_one_is_touched() {
        assert_eq!(trace(None), (0, "DLSVCITAPR".to_owned()));
    }

    #[test]
    fn a_failure_removes_the_temporary_file_once_it_is_written() {
        for (fault, rc, steps) in [
            (Step::Describe, -7, "DR"),
            (Step::Load, -7, "DLR"),
            (Step::Store, -7, "DLSR"),
            (Step::Verify, -7, "DLSVXR"),
            (Step::ClearOld, 0, "DLSVCITAPR"),
            (Step::Install, -7, "DLSVCIXR"),
            (Step::Tidy, 0, "DLSVCITAPR"),
            (Step::Decision, 0, "DLSVCITAPR"),
            (Step::Report, 0, "DLSVCITAPR"),
            (Step::Release, 0, "DLSVCITAPR"),
        ] {
            assert_eq!(trace(Some(fault)), (rc, steps.to_owned()), "{fault:?}");
        }
    }
}
