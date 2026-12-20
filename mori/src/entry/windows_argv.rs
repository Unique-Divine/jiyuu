//! Rebuild the CRT's narrow Windows arguments from the UTF-16 command line.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCommandLineW() -> *mut u16;
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn WideCharToMultiByte(
        code_page: u32,
        flags: u32,
        wide: *const u16,
        wide_len: c_int,
        output: *mut c_char,
        output_len: c_int,
        default_char: *const c_char,
        used_default: *mut c_int,
    ) -> c_int;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn CommandLineToArgvW(
        command: *const u16,
        argc: *mut c_int,
    ) -> *mut *mut u16;
}

struct WideArgs(*mut *mut u16);

impl Drop for WideArgs {
    fn drop(&mut self) {
        // SAFETY: CommandLineToArgvW allocated this block with LocalAlloc.
        unsafe { LocalFree(self.0.cast()) };
    }
}

fn convert(wide: *const u16) -> Option<Vec<u8>> {
    const CP_UTF8: u32 = 65001;
    const WC_ERR_INVALID_CHARS: u32 = 0x80;
    // SAFETY: each wide argument returned by CommandLineToArgvW is NUL-terminated.
    let len = unsafe {
        WideCharToMultiByte(
            CP_UTF8,
            WC_ERR_INVALID_CHARS,
            wide,
            -1,
            ptr::null_mut(),
            0,
            ptr::null(),
            ptr::null_mut(),
        )
    };
    if len <= 0 {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len as usize).ok()?;
    bytes.resize(len as usize, 0);
    // SAFETY: the output is writable for the size just requested from Win32.
    let copied = unsafe {
        WideCharToMultiByte(
            CP_UTF8,
            WC_ERR_INVALID_CHARS,
            wide,
            -1,
            bytes.as_mut_ptr().cast(),
            len,
            ptr::null(),
            ptr::null_mut(),
        )
    };
    (copied == len).then_some(bytes)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_win_utf8_argv(
    out_argc: *mut c_int,
) -> *mut *mut c_char {
    if out_argc.is_null() {
        return ptr::null_mut();
    }
    let mut argc = 0;
    // SAFETY: the command line belongs to the process and argc is writable.
    let wide = unsafe { CommandLineToArgvW(GetCommandLineW(), &mut argc) };
    if wide.is_null() {
        return ptr::null_mut();
    }
    let wide = WideArgs(wide);
    if argc <= 0 {
        return ptr::null_mut();
    }
    // SAFETY: Win32 returned argc initialized wide argument pointers.
    let args = unsafe { std::slice::from_raw_parts(wide.0, argc as usize) };
    let mut converted = Vec::new();
    let mut argv = Vec::new();
    if converted.try_reserve_exact(args.len()).is_err()
        || argv.try_reserve_exact(args.len() + 1).is_err()
    {
        return ptr::null_mut();
    }
    for &arg in args {
        let Some(bytes) = convert(arg) else {
            return ptr::null_mut();
        };
        converted.push(bytes);
    }
    for bytes in converted {
        // The native entry deliberately retains argument storage for process lifetime.
        let bytes = bytes.leak();
        crate::ffi_output::bytes(bytes);
        argv.push(bytes.as_mut_ptr().cast());
    }
    argv.push(ptr::null_mut());
    // SAFETY: the caller supplies a writable argc output.
    unsafe { crate::ffi_output::write(out_argc, argc) };
    crate::ffi_output::rows(&argv);
    argv.leak().as_mut_ptr()
}
