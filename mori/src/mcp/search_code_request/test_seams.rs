//! Entry points that tests/test_mcp.c calls directly.

use std::ffi::{CStr, c_char};
use std::ptr;

use super::gather::{Gathered, RawMatch};
use super::operands::{self, Scope};
use super::{Request, Response};
use crate::ffi_output::c_str;
use crate::request::optional;

fn render(data: &Gathered, json: bool) -> *mut c_char {
    let mut request = Request::parse(b"{}");
    request.json = json;
    request.results.limit = data.results.len();
    request.raw.limit = data.raw.len();
    Response::new(&request, data, c"")
        .render_fixture()
        // SAFETY: C copies the text for the test, which frees it.
        .map_or(ptr::null_mut(), |text| unsafe {
            cbm_mcp_heap_strdup(c_str(&text))
        })
}

/// # Safety
/// `content` is NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_render_raw_preview_for_testing(
    content: *const c_char,
    offset_set: bool,
    offset: usize,
    json: bool,
) -> *mut c_char {
    // SAFETY: The test lends the string.
    let Some(content) = (unsafe { optional(content) }) else {
        return ptr::null_mut();
    };
    let row = RawMatch::new(
        c"fixture.raw".to_owned(),
        7,
        content.to_bytes(),
        offset_set.then_some(offset),
        None,
    );
    let data = Gathered {
        raw_count: 1,
        raw_content_truncated: usize::from(row.truncated()),
        raw: vec![row],
        grep_count: 1,
        ..Gathered::default()
    };
    render(&data, json)
}

/// # Safety
/// `file_pattern` is NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_search_code_file_pattern_can_prefilter(
    file_pattern: *const c_char,
) -> bool {
    // SAFETY: The test lends the string.
    unsafe { optional(file_pattern) }
        .is_some_and(|pattern| operands::can_prefilter(pattern.to_bytes()))
}

/// # Safety
/// Each argument is NULL or a terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_search_code_windows_path_matches_prefilter(
    path: *const c_char,
    file_pattern: *const c_char,
) -> bool {
    // SAFETY: The test lends both strings.
    let (path, pattern) = unsafe { (optional(path), optional(file_pattern)) };
    path.zip(pattern).is_some_and(|(path, pattern)| {
        let pattern = pattern.to_bytes();
        operands::can_prefilter(pattern)
            && operands::matches_suffix(path.to_bytes(), pattern)
    })
}

/// # Safety
/// `command` holds `size` bytes, `file_pattern` may be NULL, and the other
/// strings are terminated.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_search_code_build_grep_cmd(
    command: *mut c_char,
    size: usize,
    use_regex: bool,
    scoped: bool,
    file_pattern: *const c_char,
    pattern_file: *const c_char,
    list: *const c_char,
    root: *const c_char,
) {
    // SAFETY: The test lends the strings and the buffer.
    unsafe {
        let scope = if scoped {
            Scope::List(CStr::from_ptr(list))
        } else {
            Scope::Directory(CStr::from_ptr(root))
        };
        let text = operands::powershell_command(
            &scope,
            optional(file_pattern),
            CStr::from_ptr(pattern_file),
            use_regex,
        );
        let text = text.as_bytes_with_nul();
        assert!(text.len() <= size, "the command does not fit");
        ptr::copy_nonoverlapping(text.as_ptr().cast(), command, text.len());
        crate::ffi_output::written(command, text.len());
    }
}

unsafe extern "C" {
    fn cbm_mcp_heap_strdup(text: *const c_char) -> *mut c_char;
}
