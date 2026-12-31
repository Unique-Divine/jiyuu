//! The order in which an index is exported into its project.

use std::ffi::c_int;

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
// Keep the discriminants aligned with cbm_artifact_step_t.
enum Step {
    Folder = 0,
    Copy = 1,
    Compress = 2,
    Store = 3,
    Count = 4,
    Basis = 5,
    Describe = 6,
    /// Remove the stored index again.
    Discard = 7,
    Attributes = 8,
    Report = 9,
    Release = 10,
}

/// Run the steps. The first failure ends the export and is its result. The
/// memory of the export is released in every case.
fn export(mut step: impl FnMut(Step) -> c_int) -> c_int {
    let rc = publish(&mut step);
    step(Step::Release);
    rc
}

fn publish(step: &mut impl FnMut(Step) -> c_int) -> c_int {
    for next in [Step::Folder, Step::Copy, Step::Compress, Step::Store] {
        let rc = step(next);
        if rc != 0 {
            return rc;
        }
    }
    // An export without counts or without the mark of a clean checkout is
    // still good.
    step(Step::Count);
    step(Step::Basis);
    let rc = step(Step::Describe);
    if rc != 0 {
        // The old description does not fit the new index.
        step(Step::Discard);
        return rc;
    }
    step(Step::Attributes);
    step(Step::Report);
    0
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Step, c_int};
    use std::ffi::c_void;

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_export(
        data: *mut c_void,
        step: unsafe extern "C" fn(*mut c_void, Step) -> c_int,
    ) -> c_int {
        // SAFETY: C lends its state for this call. Each step returns before
        // the next one starts.
        super::export(|next| unsafe { step(data, next) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The steps of an export in which `fault` fails with -7.
    fn trace(fault: Option<Step>) -> (c_int, String) {
        let mut steps = String::new();
        let rc = export(|step| {
            steps.push(b"FCZSNBDXAPR"[step as usize] as char);
            if fault == Some(step) { -7 } else { 0 }
        });
        (rc, steps)
    }

    #[test]
    fn an_index_is_stored_before_its_description() {
        assert_eq!(trace(None), (0, "FCZSNBDAPR".to_owned()));
    }

    #[test]
    fn a_failure_ends_the_export_and_releases_its_memory() {
        for (fault, rc, steps) in [
            (Step::Folder, -7, "FR"),
            (Step::Copy, -7, "FCR"),
            (Step::Compress, -7, "FCZR"),
            (Step::Store, -7, "FCZSR"),
            (Step::Count, 0, "FCZSNBDAPR"),
            (Step::Basis, 0, "FCZSNBDAPR"),
            (Step::Describe, -7, "FCZSNBDXR"),
            (Step::Attributes, 0, "FCZSNBDAPR"),
            (Step::Report, 0, "FCZSNBDAPR"),
            (Step::Release, 0, "FCZSNBDAPR"),
        ] {
            assert_eq!(trace(Some(fault)), (rc, steps.to_owned()), "{fault:?}");
        }
    }
}
