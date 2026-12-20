//! C symbols the config editors reference, defined for pure-Rust test builds
//! that link no C.

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use crate::clients::{
    config_edit_path_follow_add_root, config_edit_path_follow_clear,
};

// shortcut: follows every symlink, while the C walk follows only links the
// user owns. Port foundation/compat_fs.c if a pure-Rust test needs that rule.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mkdir_p_ex(
    path: *const c_char,
    mode: c_int,
    _policy: c_uint,
) -> bool {
    if path.is_null() {
        return false;
    }
    // SAFETY: callers pass a NUL-terminated path.
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    !path.is_empty()
        && std::fs::DirBuilder::new()
            .recursive(true)
            .mode(mode as u32)
            .create(Path::new(std::ffi::OsStr::from_bytes(path)))
            .is_ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_config_edit_path_follow_add_root(
    root: *const c_char,
) -> c_int {
    if root.is_null() {
        return -1;
    }
    // SAFETY: callers pass a NUL-terminated path.
    let root = unsafe { CStr::from_ptr(root) }.to_bytes();
    match config_edit_path_follow_add_root(Path::new(
        std::ffi::OsStr::from_bytes(root),
    )) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_config_edit_path_follow_clear() {
    config_edit_path_follow_clear();
}
