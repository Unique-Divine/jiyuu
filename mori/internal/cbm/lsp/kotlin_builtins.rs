//! Materialize graph targets for the Kotlin resolver's universal methods.

use std::ffi::{CStr, c_char, c_int, c_void};

const ANY_NODES: [(&CStr, &CStr, &CStr); 4] = [
    (c"kotlin.Any", c"Any", c"Class"),
    (c"kotlin.Any.toString", c"toString", c"Method"),
    (c"kotlin.Any.equals", c"equals", c"Method"),
    (c"kotlin.Any.hashCode", c"hashCode", c"Method"),
];

unsafe extern "C" {
    fn cbm_kotlin_push_builtin_def(
        result: *mut c_void,
        arena: *mut c_void,
        qn: *const c_char,
        name: *const c_char,
        label: *const c_char,
        file_path: *const c_char,
        line: c_int,
    );
}

/// # Safety
///
/// Non-null pointers must refer to a live file result and its arena. The
/// caller must have exclusive access to the result's definition array.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_inject_builtins(
    result: *mut c_void,
    arena: *mut c_void,
) {
    if result.is_null() || arena.is_null() {
        return;
    }
    for (qn, name, label) in ANY_NODES {
        // SAFETY: The caller lends the result and arena. The strings are
        // static and stay live for the definitions' lifetime.
        unsafe {
            cbm_kotlin_push_builtin_def(
                result,
                arena,
                qn.as_ptr(),
                name.as_ptr(),
                label.as_ptr(),
                c"<kotlin-builtins>".as_ptr(),
                1,
            );
        }
    }
}
