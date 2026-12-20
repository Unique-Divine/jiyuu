//! Structured log events for the settings database.

use std::ffi::CStr;

pub(super) type Field<'a> = (&'a CStr, &'a CStr);

#[derive(Clone, Copy)]
pub(super) enum Level {
    Warn = 2,
    Error = 3,
}

#[cfg(test)]
pub(super) type Sink = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    /// Receives each event name logged on this thread.
    pub(super) static SINK: std::cell::RefCell<Option<Sink>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn event(
    level: Level,
    name: &CStr,
    first: Field<'_>,
    second: Option<Field<'_>>,
) {
    #[cfg(test)]
    {
        // Taken out for the call: the sink may run SQL that logs again.
        let sink = SINK.with(|sink| sink.borrow_mut().take());
        if let Some(mut sink) = sink {
            sink(&name.to_string_lossy());
            SINK.with(|slot| {
                slot.borrow_mut().get_or_insert(sink);
            });
        }
    }
    #[cfg(feature = "native-engine-abi")]
    {
        use std::ffi::{c_char, c_int};
        use std::ptr::null;

        unsafe extern "C" {
            fn cbm_log(level: c_int, msg: *const c_char, ...);
        }
        // SAFETY: every argument is a live C string and each list ends in
        // NULL, as cbm_log requires.
        unsafe {
            match second {
                Some(second) => cbm_log(
                    level as c_int,
                    name.as_ptr(),
                    first.0.as_ptr(),
                    first.1.as_ptr(),
                    second.0.as_ptr(),
                    second.1.as_ptr(),
                    null::<c_char>(),
                ),
                None => cbm_log(
                    level as c_int,
                    name.as_ptr(),
                    first.0.as_ptr(),
                    first.1.as_ptr(),
                    null::<c_char>(),
                ),
            }
        }
    }
    #[cfg(not(feature = "native-engine-abi"))]
    let _ = (level, first, second);
}
