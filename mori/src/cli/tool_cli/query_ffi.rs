//! Tool schema lookup and stdin classification over the C ABI.

use super::query_cli;
use std::ffi::{CStr, c_char, c_int};
use std::mem::MaybeUninit;

unsafe extern "C" {
    fn cbm_mcp_tool_input_schema(tool: *const c_char) -> *const c_char;
}

pub(super) unsafe fn schema(tool: *const c_char) -> Option<&'static str> {
    if tool.is_null() {
        return None;
    }
    // SAFETY: the caller provides a C tool name; the schema has static lifetime.
    let ptr = unsafe { cbm_mcp_tool_input_schema(tool) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the tool table returns a NUL-terminated schema constant.
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_stdin_kind(fd: c_int) -> c_int {
    // SAFETY: isatty and fstat accept any descriptor, including invalid ones.
    unsafe {
        if libc::isatty(fd) != 0 {
            return 0;
        }
        let mut stat = MaybeUninit::<libc::stat>::uninit();
        if libc::fstat(fd, stat.as_mut_ptr()) == 0 {
            let mode = stat.assume_init().st_mode;
            #[cfg(windows)]
            let mode = i32::from(mode);
            if mode & libc::S_IFMT == libc::S_IFREG {
                return 1;
            }
        }
    }
    2
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_args_from_stdin_allowed(
    tool: *const c_char,
    kind: c_int,
) -> bool {
    // SAFETY: a non-null tool name is a C string.
    unsafe { schema(tool) }.is_some_and(|s| query_cli::stdin_allowed(s, kind))
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "query_ffi_test.rs"]
mod tests;
