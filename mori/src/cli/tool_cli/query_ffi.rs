//! C ABI for tool argument parsing, help, and stdin classification.

use super::progress_ffi::stdout_stream;
use super::query_cli;
use crate::ffi_output;
use std::ffi::{CStr, CString, c_char, c_int};
use std::io::Write;
use std::{mem::MaybeUninit, ptr};

unsafe extern "C" {
    fn cbm_mcp_tool_input_schema(tool: *const c_char) -> *const c_char;
}

unsafe fn schema(tool: *const c_char) -> Option<&'static str> {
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

fn duplicate(bytes: Vec<u8>) -> *mut c_char {
    let Ok(text) = CString::new(bytes) else {
        return ptr::null_mut();
    };
    // SAFETY: text is a live C string; strdup allocates via the C allocator.
    unsafe { libc::strdup(ffi_output::c_str(&text)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_build_args_json(
    tool: *const c_char,
    argc: c_int,
    argv: *mut *mut c_char,
    error: *mut *mut c_char,
) -> *mut c_char {
    if !error.is_null() {
        // SAFETY: the caller supplies a writable error pointer.
        unsafe {
            ffi_output::write(error, ptr::null_mut());
        }
    }
    if tool.is_null() || argc < 0 || (argc > 0 && argv.is_null()) {
        return ptr::null_mut();
    }
    // SAFETY: the caller supplies a NUL-terminated tool name and argc slots.
    let tool_name = unsafe { CStr::from_ptr(tool) }.to_bytes();
    let argv = if argc == 0 {
        &[]
    } else {
        // SAFETY: the caller supplies argc live argv slots.
        unsafe { std::slice::from_raw_parts(argv, argc as usize) }
    };
    let args = argv
        .iter()
        .map(|&arg| {
            if arg.is_null() {
                return None;
            }
            // SAFETY: every non-null argument slot references a C string.
            Some(unsafe { CStr::from_ptr(arg) }.to_bytes())
        })
        .collect::<Option<Vec<_>>>();
    let Some(args) = args else {
        return ptr::null_mut();
    };
    // SAFETY: the caller's tool name is still live.
    let schema = unsafe { schema(tool) };
    match query_cli::build_args_bytes(tool_name, schema, args.into_iter()) {
        Ok(bytes) => duplicate(bytes),
        Err(message) => {
            if !error.is_null() && !message.is_empty() {
                // SAFETY: the caller supplies a writable error pointer.
                unsafe {
                    ffi_output::write(error, duplicate(message));
                }
            }
            ptr::null_mut()
        }
    }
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_print_tool_help(tool: *const c_char) -> c_int {
    // SAFETY: a non-null tool name is a C string.
    let Some(schema) = (unsafe { schema(tool) }) else {
        return -1;
    };
    // SAFETY: schema lookup succeeded, so tool is a live C string.
    let tool = unsafe { CStr::from_ptr(tool) }.to_string_lossy();
    let _ = stdout_stream()
        .write_all(query_cli::tool_help(&tool, schema).as_bytes());
    0
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "query_ffi_test.rs"]
mod tests;
