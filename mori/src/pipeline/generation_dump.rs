//! Order the steps that turn a finished full build into a published database.

use std::ffi::c_int;

#[repr(C)]
struct GenerationDump {
    _opaque: [u8; 0],
}

type Action = unsafe extern "C" fn(*mut GenerationDump);
type Status = unsafe extern "C" fn(*mut GenerationDump) -> c_int;

#[repr(C)]
struct GenerationDumpOps {
    prepare: Status,
    manifest: Status,
    coverage: Action,
    count: Action,
    publish: Status,
    report: Action,
    report_capped: Action,
    release: Action,
}

/// Publish the build and say how that ended. The first failing step decides
/// the result, and C always gets its memory back.
#[cfg_attr(feature = "native-engine-abi", unsafe(no_mangle))]
unsafe extern "C" fn cbm_rust_generation_dump(
    dump: *mut GenerationDump,
    ops: &GenerationDumpOps,
    ignored_stored: c_int,
    ignored_total: c_int,
) -> c_int {
    // SAFETY: C lends the dump and its matching callbacks for this call.
    unsafe {
        let mut rc = (ops.prepare)(dump);
        if rc == 0 {
            rc = (ops.manifest)(dump);
        }
        if rc == 0 {
            (ops.coverage)(dump);
            // Publishing empties the graph, so its size is taken first. A
            // count of 0 would switch off the check for lost results.
            (ops.count)(dump);
            rc = (ops.publish)(dump);
        }
        if rc == 0 {
            (ops.report)(dump);
            if ignored_total > ignored_stored {
                (ops.report_capped)(dump);
            }
        }
        (ops.release)(dump);
        rc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Trace {
        calls: String,
        fails: char,
    }

    /// Record one step, and fail it with 7 if the test asks for that.
    ///
    /// # Safety
    /// `dump` points to a live [`Trace`] that nothing else borrows.
    unsafe fn step(dump: *mut GenerationDump, name: char) -> c_int {
        // SAFETY: the caller upholds it.
        let trace = unsafe { &mut *dump.cast::<Trace>() };
        trace.calls.push(name);
        if trace.fails == name { 7 } else { 0 }
    }

    macro_rules! steps {
        ($($name:ident => $step:literal $(-> $status:ty)?),+ $(,)?) => {
            $(unsafe extern "C" fn $name(
                dump: *mut GenerationDump,
            ) $(-> $status)? {
                // SAFETY: the test lends a live trace.
                let _rc = unsafe { step(dump, $step) };
                $(_rc as $status)?
            })+
        };
    }
    steps!(
        prepare => 'p' -> c_int,
        manifest => 'm' -> c_int,
        coverage => 'c',
        count => 'n',
        publish => 'w' -> c_int,
        report => 'r',
        report_capped => 'i',
        release => 'f',
    );

    #[test]
    fn the_first_failure_decides_and_memory_is_always_released() {
        const OPS: GenerationDumpOps = GenerationDumpOps {
            prepare,
            manifest,
            coverage,
            count,
            publish,
            report,
            report_capped,
            release,
        };
        for (fails, total, rc, calls) in [
            (' ', 2, 0, "pmcnwrf"),
            (' ', 3, 0, "pmcnwrif"),
            ('p', 3, 7, "pf"),
            ('m', 3, 7, "pmf"),
            ('w', 3, 7, "pmcnwf"),
        ] {
            let mut trace = Trace {
                fails,
                ..Trace::default()
            };
            let dump = (&raw mut trace).cast();
            // SAFETY: the trace outlives the call and matches the callbacks.
            let ended =
                unsafe { cbm_rust_generation_dump(dump, &OPS, 2, total) };
            assert_eq!(ended, rc);
            assert_eq!(trace.calls, calls);
        }
    }
}
