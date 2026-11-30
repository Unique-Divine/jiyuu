//! Convert scoped C++ identifiers to the resolver's qualified-name format.

use std::ffi::{CStr, c_char};
use std::ptr::null;
use std::slice;

use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::ts_type_text::ffi::mark_written;

/// The caller lends a NUL-terminated name and a live arena, or null for either.
/// The returned name borrows the arena or the original input on allocation failure.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_build_qn(
    arena: *mut Arena,
    text: *const c_char,
) -> *const c_char {
    if text.is_null() {
        return null();
    }
    // SAFETY: The caller lends the input through this function. The arena
    // allocates a disjoint buffer for the name, which cannot grow.
    unsafe {
        let bytes = CStr::from_ptr(text).to_bytes();
        let buf = cbm_arena_alloc(arena, bytes.len() + 1).cast::<u8>();
        if buf.is_null() {
            return text;
        }
        let mut i = 0;
        let mut written = 0;
        while i < bytes.len() {
            let byte = if let Some(next) = bytes[i..].strip_prefix(b"::") {
                let end =
                    next.iter().position(|&b| b == b':').unwrap_or(next.len());
                if matches!(&next[..end], b"__1" | b"__cxx11" | b"__gnu_cxx")
                    && next[end..].starts_with(b"::")
                {
                    i += end + 4;
                    continue;
                }
                i += 2;
                b'.'
            } else {
                let byte = bytes[i];
                i += 1;
                byte
            };
            buf.add(written).write(byte);
            written += 1;
        }
        buf.add(written).write(0);
        mark_written(slice::from_raw_parts(buf, written + 1));
        buf.cast()
    }
}
