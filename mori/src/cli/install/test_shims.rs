//! C symbols the client path helpers reference, defined for pure-Rust test
//! builds that link no C. Every variable reads as unset, so these tests
//! never see the settings of the machine they run on.

use std::ffi::{c_char, c_int, c_void};

#[unsafe(no_mangle)]
extern "C" fn cbm_env_dup(_name: *const c_char) -> *mut c_char {
    std::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn cbm_free(_class: c_int, _value: *mut c_void) {}

#[unsafe(no_mangle)]
extern "C" fn cbm_get_home_dir() -> *const c_char {
    std::ptr::null()
}
