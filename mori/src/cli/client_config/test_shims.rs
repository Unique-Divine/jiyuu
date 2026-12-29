//! C symbols the config editors reference, defined for pure-Rust test builds
//! that link no C.

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::path::Path;

// shortcut: follows every symlink, while the C walk follows only links the
// user owns. Port foundation/compat_fs.c if a pure-Rust test needs that rule.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mkdir_p_ex(
    path: *const c_char,
    #[cfg_attr(windows, allow(unused_variables))] mode: c_int,
    _policy: c_uint,
) -> bool {
    if path.is_null() {
        return false;
    }
    // SAFETY: callers pass a NUL-terminated path.
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode as u32);
        std::ffi::OsStr::from_bytes(path)
    };
    // Windows has no mode, and its paths cross the C boundary as UTF-8.
    #[cfg(windows)]
    let Ok(path) = std::str::from_utf8(path) else {
        return false;
    };
    !path.is_empty() && builder.create(Path::new(path)).is_ok()
}
