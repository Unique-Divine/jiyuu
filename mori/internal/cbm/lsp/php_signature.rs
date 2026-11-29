//! Read the PHP signature and pipe-separated lists stored on definitions.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::php_names::{cbm_arena_sprintf, dotted, is_builtin};

unsafe extern "C" {
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

/// # Safety
///
/// C supplies the destination arena and live NUL-terminated strings. When
/// use_count is positive both arrays contain that many string pointers.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_parse_return_type_text(
    arena: *mut Arena,
    text: *const c_char,
    module: *const c_char,
    namespace: *const c_char,
    use_names: *const *const c_char,
    use_targets: *const *const c_char,
    use_count: c_int,
) -> Type {
    if text.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    let mut text = unsafe { CStr::from_ptr(text) }.to_bytes();
    while let [b':' | b' ' | b'?', rest @ ..] = text {
        text = rest;
    }
    if is_builtin(text) {
        return unsafe { cbm_type_builtin(arena.cast(), text.as_ptr().cast()) };
    }
    let mut first = text
        .split(|byte| matches!(byte, b'|' | b'&'))
        .next()
        .unwrap_or_default();
    while let [b' ' | b'?', rest @ ..] = first {
        first = rest;
    }
    while let [rest @ .., b' '] = first {
        first = rest;
    }
    if first.is_empty() || first == b"null" {
        return unsafe { cbm_type_unknown() };
    }
    if is_builtin(first) {
        let token = unsafe {
            cbm_arena_strndup(arena.cast(), first.as_ptr().cast(), first.len())
        };
        return if token.is_null() {
            unsafe { cbm_type_unknown() }
        } else {
            unsafe { cbm_type_builtin(arena.cast(), token) }
        };
    }
    if let [b'\\', absolute @ ..] = first {
        return unsafe { cbm_type_named(arena.cast(), dotted(arena, absolute)) };
    }
    let separator = first.iter().position(|&byte| byte == b'\\');
    let split = separator.unwrap_or(first.len());
    for i in 0..(use_count.max(0) as usize) {
        // SAFETY: The function's C caller supplies both live arrays.
        let alias = unsafe { CStr::from_ptr(*use_names.add(i)) };
        if alias.to_bytes() == &first[..split] {
            let target = unsafe { *use_targets.add(i) };
            let name: *const c_char = if separator.is_some() {
                let rest = unsafe { dotted(arena, &first[split..]) };
                unsafe {
                    cbm_arena_sprintf(arena, c"%s%s".as_ptr(), target, rest)
                }
            } else {
                target
            };
            return unsafe { cbm_type_named(arena.cast(), name) };
        }
    }

    let prefix = if !namespace.is_null() && unsafe { *namespace } != 0 {
        namespace
    } else {
        module
    };
    let relative = unsafe { dotted(arena, first) };
    let name = if prefix.is_null() {
        relative
    } else {
        unsafe { cbm_arena_sprintf(arena, c"%s.%s".as_ptr(), prefix, relative) }
    };
    unsafe { cbm_type_named(arena.cast(), name) }
}

/// # Safety
///
/// C lends the file arena and a nullable NUL-terminated list.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_split_pipe(
    arena: *mut Arena,
    text: *const c_char,
) -> *mut *const c_char {
    if text.is_null() {
        return ptr::null_mut();
    }
    let text = unsafe { CStr::from_ptr(text) }.to_bytes();
    if text.is_empty() {
        return ptr::null_mut();
    }
    let count = 1 + text.iter().filter(|&&byte| byte == b'|').count();
    let Some(size) = (count + 1).checked_mul(size_of::<*const c_char>()) else {
        return ptr::null_mut();
    };
    let out = unsafe { cbm_arena_alloc(arena, size) }.cast::<*const c_char>();
    if out.is_null() {
        return out;
    }
    for (i, part) in text.split(|&byte| byte == b'|').enumerate() {
        let part = unsafe {
            cbm_arena_strndup(arena.cast(), part.as_ptr().cast(), part.len())
        };
        if part.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: The arena allocated one slot per component plus a terminator.
        unsafe { out.add(i).write(part) };
    }
    unsafe {
        out.add(count).write(ptr::null());
        cbm_ffi_mark_written(out.cast(), size);
    }
    out
}
