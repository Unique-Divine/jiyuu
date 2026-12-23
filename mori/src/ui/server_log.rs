//! `cbm_log` lines of the UI server.

use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use crate::ffi_output::c_str;

const INFO: c_int = 1;
const WARN: c_int = 2;
const ERROR: c_int = 3;

unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
}

type Field<'a> = (&'a CStr, &'a CStr);

/// At most three fields.
fn write(level: c_int, event: &CStr, fields: &[Field<'_>]) {
    // The fields end at the first NULL key.
    let field = |index: usize| {
        fields
            .get(index)
            .map_or((ptr::null(), ptr::null()), |(key, value)| {
                (c_str(key), c_str(value))
            })
    };
    let [a, b, c] = [field(0), field(1), field(2)];
    // SAFETY: every argument is a live C string, and a NULL key ends them.
    unsafe {
        cbm_log(
            level,
            c_str(event),
            a.0,
            a.1,
            b.0,
            b.1,
            c.0,
            c.1,
            ptr::null::<c_char>(),
        );
    }
}

pub(super) fn info(event: &CStr, fields: &[Field<'_>]) {
    write(INFO, event, fields);
}

pub(super) fn warn(event: &CStr, fields: &[Field<'_>]) {
    write(WARN, event, fields);
}

pub(super) fn error(event: &CStr, fields: &[Field<'_>]) {
    write(ERROR, event, fields);
}
