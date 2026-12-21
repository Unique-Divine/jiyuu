//! C symbols the client code references, defined for pure-Rust test builds
//! that link no C.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

fn env_c_string(name: &CStr) -> Option<CString> {
    let value = std::env::var_os(name.to_str().ok()?)?;
    CString::new(value.into_encoded_bytes()).ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_env_dup(name: *const c_char) -> *mut c_char {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: callers pass a NUL-terminated variable name.
    let name = unsafe { CStr::from_ptr(name) };
    if name.is_empty() {
        return std::ptr::null_mut();
    }
    env_c_string(name).map_or(std::ptr::null_mut(), CString::into_raw)
}

// shortcut: frees only what the cbm_env_dup above returned, its one caller in
// a build without C. Port foundation/mem_core.c if another block reaches it.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_free(_class: c_int, block: *mut c_void) {
    if !block.is_null() {
        // SAFETY: the block came from CString::into_raw in cbm_env_dup.
        drop(unsafe { CString::from_raw(block.cast()) });
    }
}

// shortcut: no path separator normalization, which only changes a Windows
// home. Port cbm_normalize_path_sep if a Windows test compares the result.
#[unsafe(no_mangle)]
extern "C" fn cbm_get_home_dir() -> *const c_char {
    thread_local! {
        static HOME: RefCell<Option<CString>> = const { RefCell::new(None) };
    }
    HOME.with_borrow_mut(|home| {
        *home = [c"HOME", c"USERPROFILE"]
            .into_iter()
            .filter_map(env_c_string)
            .find(|value| !value.is_empty());
        home.as_ref()
            .map_or(std::ptr::null(), |value| value.as_ptr())
    })
}

// The tool registry is C. Without it every tool has no description and no
// schema; tests that read the real registry need feature `c-backend`.
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tool_description(_name: *const c_char) -> *const c_char {
    std::ptr::null()
}

#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tool_input_schema(_name: *const c_char) -> *const c_char {
    std::ptr::null()
}

// shortcut: reports no directory, as when the variable is unset. Tests name
// these directories through `with_test_env`. Read `APPDATA` and
// `LOCALAPPDATA` here if a Windows test needs the real ones.
#[cfg(windows)]
#[unsafe(no_mangle)]
extern "C" fn cbm_app_config_dir() -> *const c_char {
    std::ptr::null()
}

#[cfg(windows)]
#[unsafe(no_mangle)]
extern "C" fn cbm_app_local_dir() -> *const c_char {
    std::ptr::null()
}
