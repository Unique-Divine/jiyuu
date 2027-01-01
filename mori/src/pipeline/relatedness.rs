//! Which passes run again over the staged graph after an index repair.
//!
//! One definition changes the word weights, and with them the vectors, scores
//! and document candidates of all others. A repair that touched one therefore
//! runs these passes over the whole graph. So does a changed call, since a vector
//! holds the names of callers and callees. Otherwise only the changed documents
//! need new candidates.

use std::ffi::c_int;

const FAILED: c_int = -1;

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
// Keep the discriminants aligned with cbm_related_step_t.
pub(crate) enum Step {
    Load = 0,
    /// A Route can join two files, and some have no edge that would bring them
    /// back with the file.
    Routes = 1,
    DecoratorTags = 2,
    Similarity = 3,
    SemanticEdges = 4,
    /// A method and the one it overrides can be in two files.
    Overrides = 5,
    Write = 6,
    Documents = 7,
}

/// Run the steps. `purged` is 1 if the repair removed a definition, 0 if not
/// and negative if that is unknown. `defines` says the same of one changed
/// file, and `calls` of the calls that the repair changed. Returns the result and
/// whether the whole graph was the scope.
fn run(
    purged: c_int,
    changed: c_int,
    fast: bool,
    defines: impl FnMut(c_int) -> c_int,
    calls: impl FnOnce() -> c_int,
    mut step: impl FnMut(Step) -> c_int,
) -> (c_int, bool) {
    let found = match purged {
        0 => (0..changed)
            .map(defines)
            .chain(std::iter::once_with(calls))
            .find(|&found| found != 0),
        known => Some(known),
    };
    let whole = found.is_some();
    if found.is_some_and(|found| found < 0) {
        return (FAILED, whole);
    }
    for next in [Step::Load, Step::Routes] {
        let rc = step(next);
        if rc != 0 {
            return (rc, whole);
        }
    }
    if !whole {
        return (step(Step::Documents), whole);
    }
    // Neither the tags nor the overrides can fail the repair.
    step(Step::DecoratorTags);
    if !fast {
        let rc = step(Step::Similarity);
        if rc != 0 {
            return (rc, whole);
        }
    }
    // This does nothing in fast mode without candidates.
    let rc = step(Step::SemanticEdges);
    if rc != 0 {
        return (rc, whole);
    }
    step(Step::Overrides);
    (step(Step::Write), whole)
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Step, c_int};
    use std::ffi::c_void;

    #[repr(C)]
    struct Operations {
        defines: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        calls: unsafe extern "C" fn(*mut c_void) -> c_int,
        step: unsafe extern "C" fn(*mut c_void, Step) -> c_int,
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_related_steps(
        data: *mut c_void,
        ops: *const Operations,
        purged: c_int,
        changed: c_int,
        fast: bool,
        whole: *mut bool,
    ) -> c_int {
        // SAFETY: C lends the table, its state and `whole` for this call. Both
        // callbacks return before the next one starts.
        unsafe {
            let ops = &*ops;
            let (rc, scope) = super::run(
                purged,
                changed,
                fast,
                |file| (ops.defines)(data, file),
                || (ops.calls)(data),
                |step| (ops.step)(data, step),
            );
            whole.write(scope);
            rc
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The steps of one run, where `fault` fails with 7.
    fn trace(
        purged: c_int,
        files: &[c_int],
        fast: bool,
        fault: Option<Step>,
    ) -> (c_int, bool, String, usize) {
        trace_calls(purged, files, 0, fast, fault)
    }

    fn trace_calls(
        purged: c_int,
        files: &[c_int],
        calls: c_int,
        fast: bool,
        fault: Option<Step>,
    ) -> (c_int, bool, String, usize) {
        let mut steps = String::new();
        let mut asked = 0;
        let (rc, whole) = run(
            purged,
            files.len() as c_int,
            fast,
            |file| {
                asked += 1;
                files[file as usize]
            },
            || calls,
            |step| {
                steps.push(b"LRTSEOWD"[step as usize] as char);
                if fault == Some(step) { 7 } else { 0 }
            },
        );
        (rc, whole, steps, asked)
    }

    #[test]
    fn a_touched_definition_runs_every_pass() {
        let every = |asked| (0, true, "LRTSEOW".to_owned(), asked);
        assert_eq!(trace(1, &[0, 0], false, None), every(0));
        // The first file that defines something settles it.
        assert_eq!(trace(0, &[0, 1, 0], false, None), every(2));
        let fast = (0, true, "LRTEOW".to_owned(), 0);
        assert_eq!(trace(1, &[], true, None), fast);
    }

    #[test]
    fn other_changes_only_need_new_document_candidates() {
        let documents = (0, false, "LRD".to_owned(), 2);
        assert_eq!(trace(0, &[0, 0], false, None), documents);
    }

    #[test]
    fn a_changed_call_runs_every_pass() {
        let every = (0, true, "LRTSEOW".to_owned(), 2);
        assert_eq!(trace_calls(0, &[0, 0], 1, false, None), every);
        let stopped = (FAILED, true, String::new(), 2);
        assert_eq!(trace_calls(0, &[0, 0], -1, false, None), stopped);
    }

    #[test]
    fn an_unknown_definition_stops_before_the_load() {
        let stopped = |asked| (FAILED, true, String::new(), asked);
        assert_eq!(trace(-1, &[0], false, None), stopped(0));
        assert_eq!(trace(0, &[0, -1, 1], false, None), stopped(2));
    }

    #[test]
    fn only_some_steps_can_fail_the_repair() {
        for (fault, rc, steps) in [
            (Step::Load, 7, "L"),
            (Step::Routes, 7, "LR"),
            (Step::DecoratorTags, 0, "LRTSEOW"),
            (Step::Similarity, 7, "LRTS"),
            (Step::SemanticEdges, 7, "LRTSE"),
            (Step::Overrides, 0, "LRTSEOW"),
            (Step::Write, 7, "LRTSEOW"),
        ] {
            let expected = (rc, true, steps.to_owned(), 0);
            assert_eq!(trace(1, &[], false, Some(fault)), expected);
        }
        let documents = (7, false, "LRD".to_owned(), 0);
        assert_eq!(trace(0, &[], false, Some(Step::Documents)), documents);
    }
}
