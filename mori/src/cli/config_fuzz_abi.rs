//! C entry points of the config editors for tests/fuzz/cbm_fuzz.c, declared
//! in tests/fuzz/config_editors.h. The fuzz harness is their only C caller.
//!
//! Every pointer argument is null or a NUL-terminated string that stays valid
//! for the call. A null or non-UTF-8 argument is refused with -1.

use std::ffi::{CStr, c_char, c_int};

use crate::{config_json_like, config_toml_edit, config_yaml_edit};

unsafe fn text<'a>(value: *const c_char) -> Option<&'a str> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the caller passes a NUL-terminated string.
    unsafe { CStr::from_ptr(value) }.to_str().ok()
}

unsafe fn path<'a>(value: *const c_char) -> Option<&'a CStr> {
    // SAFETY: the caller passes a NUL-terminated string.
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) })
}

fn status<T, E>(result: Option<Result<T, E>>) -> c_int {
    match result {
        Some(Ok(_)) => 0,
        _ => -1,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_json_like_upsert_entry(
    file_path: *const c_char,
    object_path: *const *const c_char,
    path_len: usize,
    entry_key: *const c_char,
    entry_json: *const c_char,
) -> c_int {
    status((|| {
        if object_path.is_null() && path_len != 0 {
            return None;
        }
        let parts = (0..path_len)
            // SAFETY: object_path holds path_len strings.
            .map(|index| unsafe { text(*object_path.add(index)) })
            .collect::<Option<Vec<_>>>()?;
        // SAFETY: see the module comment.
        let (file, key, raw) =
            unsafe { (path(file_path)?, text(entry_key)?, text(entry_json)?) };
        Some(config_json_like::upsert_entry(
            file,
            &parts,
            key,
            raw.as_bytes(),
        ))
    })())
}

/// Returns 0 with content the caller frees, 1 when the file is missing, and
/// -1 on a refusal.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_json_like_read_document(
    file_path: *const c_char,
    content_out: *mut *mut c_char,
    length_out: *mut usize,
) -> c_int {
    if content_out.is_null() || length_out.is_null() {
        return -1;
    }
    // SAFETY: see the module comment.
    let Some(file) = (unsafe { path(file_path) }) else {
        return -1;
    };
    let content = match config_json_like::read_document(file) {
        Ok(Some(content)) => content,
        Ok(None) => return 1,
        Err(_) => return -1,
    };
    // SAFETY: the allocation holds the content and its terminator, and both
    // out pointers are writable.
    unsafe {
        let copy = libc::malloc(content.len() + 1).cast::<u8>();
        if copy.is_null() {
            return -1;
        }
        copy.copy_from_nonoverlapping(content.as_ptr(), content.len());
        copy.add(content.len()).write(0);
        content_out.write(copy.cast());
        length_out.write(content.len());
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_toml_upsert_managed_block(
    file_path: *const c_char,
    begin_marker: *const c_char,
    end_marker: *const c_char,
    block: *const c_char,
) -> c_int {
    // SAFETY: see the module comment.
    status((|| unsafe {
        Some(config_toml_edit::upsert_managed_block(
            text(file_path)?,
            text(begin_marker)?,
            text(end_marker)?,
            text(block)?,
        ))
    })())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_toml_remove_managed_block(
    file_path: *const c_char,
    begin_marker: *const c_char,
    end_marker: *const c_char,
) -> c_int {
    // SAFETY: see the module comment.
    status((|| unsafe {
        Some(config_toml_edit::remove_managed_block(
            text(file_path)?,
            text(begin_marker)?,
            text(end_marker)?,
        ))
    })())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_yaml_upsert_mapping_entry(
    file_path: *const c_char,
    section_key: *const c_char,
    entry_key: *const c_char,
    entry_block: *const c_char,
) -> c_int {
    // SAFETY: see the module comment.
    let result = (|| unsafe {
        config_yaml_edit::upsert_mapping_entry(
            path(file_path)?,
            text(section_key)?,
            text(entry_key)?,
            text(entry_block)?,
        )
        .ok()
    })();
    result.unwrap_or(-1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_yaml_remove_mapping_entry(
    file_path: *const c_char,
    section_key: *const c_char,
    entry_key: *const c_char,
) -> c_int {
    // SAFETY: see the module comment.
    let result = (|| unsafe {
        config_yaml_edit::remove_mapping_entry(
            path(file_path)?,
            text(section_key)?.as_bytes(),
            text(entry_key)?.as_bytes(),
        )
        .ok()
    })();
    result.unwrap_or(-1)
}
