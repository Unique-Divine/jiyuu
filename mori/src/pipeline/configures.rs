//! Config key and environment variable names use ASCII rules and byte limits.

use std::ffi::{CStr, c_char, c_int};

pub(super) fn has_config_extension(path: &[u8]) -> bool {
    matches!(
        extension(path),
        b".toml"
            | b".ini"
            | b".yaml"
            | b".yml"
            | b".cfg"
            | b".properties"
            | b".json"
            | b".xml"
            | b".conf"
            | b".env"
    )
}

pub(super) fn extension(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|&byte| byte == b'.')
        .map_or(b"", |dot| &path[dot..])
}

pub(super) fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(|&byte| byte == b'/').next().unwrap_or_default()
}

pub(super) fn contains(text: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || text.windows(needle.len()).any(|window| window == needle)
}

/// Return the number of words and the bytes written. The word count includes
/// words past the output limit, and the last byte of a nonempty buffer is
/// available for the terminator.
pub(super) fn normalize_config_key(
    key: &[u8],
    output: &mut [u8],
) -> (c_int, usize) {
    let Some(limit) = output.len().checked_sub(1) else {
        return (0, 0);
    };
    let mut words = 0;
    let mut written = 0;
    let mut emit = |word: &[u8]| {
        if written != 0 && written < limit {
            output[written] = b'_';
            written += 1;
        }
        let len = word.len().min(limit - written);
        output[written..written + len].copy_from_slice(&word[..len]);
        output[written..written + len].make_ascii_lowercase();
        written += len;
        words += 1;
    };

    for part in key[..key.len().min(511)]
        .split(|byte| matches!(byte, b' ' | b'_' | b'-' | b'.'))
        .filter(|part| !part.is_empty())
    {
        let mut start = 0;
        for (index, pair) in part.windows(2).enumerate() {
            if pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase() {
                let boundary = index + 1;
                emit(&part[start..boundary]);
                start = boundary;
            }
        }
        emit(&part[start..]);
    }

    output[written] = 0;
    (words, written)
}

/// A native string borrowed for as long as its owner keeps it live.
///
/// # Safety
/// The pointer is null or names a live NUL-terminated string for the borrow.
pub(super) unsafe fn c_bytes<'a>(ptr: *const c_char) -> Option<&'a [u8]> {
    (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr) }.to_bytes())
}

/// # Safety
/// `name` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_is_env_var_name(name: *const c_char) -> bool {
    unsafe { c_bytes(name) }.is_some_and(|name| {
        name.len() >= 2
            && name.iter().any(u8::is_ascii_uppercase)
            && name.iter().all(|byte| {
                byte.is_ascii_uppercase()
                    || byte.is_ascii_digit()
                    || *byte == b'_'
            })
    })
}

/// # Safety
/// `key` is null or NUL-terminated. A non-null `output` names `size`
/// writable bytes and does not overlap the key.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_normalize_config_key(
    key: *const c_char,
    output: *mut c_char,
    size: usize,
) -> c_int {
    let Some(key) = (unsafe { c_bytes(key) }) else {
        return 0;
    };
    if output.is_null() || size == 0 {
        return 0;
    }
    // 511 input bytes can add at most one separator per pair of bytes.
    let mut buffer = [0u8; 1024];
    let limit = size.min(buffer.len());
    let (words, written) = normalize_config_key(key, &mut buffer[..limit]);
    // A C caller can supply uninitialized storage.
    unsafe {
        std::ptr::copy_nonoverlapping(
            buffer.as_ptr(),
            output.cast(),
            written + 1,
        )
    };
    words
}

/// # Safety
/// `path` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_has_config_extension(path: *const c_char) -> bool {
    unsafe { c_bytes(path) }.is_some_and(has_config_extension)
}
