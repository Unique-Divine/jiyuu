//! Builtin spellings recognized by the C and C++ resolver.

use std::ffi::{CStr, c_char};

/// The caller lends a NUL-terminated type name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_is_builtin_type(name: *const c_char) -> bool {
    // SAFETY: The resolver lends the complete spelling for this comparison.
    is_builtin_type(unsafe { CStr::from_ptr(name) }.to_bytes())
}

pub(crate) fn is_builtin_type(name: &[u8]) -> bool {
    matches!(
        name,
        b"int"
            | b"char"
            | b"short"
            | b"long"
            | b"float"
            | b"double"
            | b"void"
            | b"bool"
            | b"size_t"
            | b"ssize_t"
            | b"ptrdiff_t"
            | b"intptr_t"
            | b"uintptr_t"
            | b"int8_t"
            | b"int16_t"
            | b"int32_t"
            | b"int64_t"
            | b"uint8_t"
            | b"uint16_t"
            | b"uint32_t"
            | b"uint64_t"
            | b"wchar_t"
            | b"char16_t"
            | b"char32_t"
            | b"char8_t"
            | b"unsigned"
            | b"signed"
    )
}

/// The caller lends a NUL-terminated function name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_is_builtin_func(name: *const c_char) -> bool {
    // SAFETY: The resolver lends the complete spelling for this comparison.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    // The registry resolves standard-library calls. Skip only these compiler spellings.
    matches!(
        name,
        b"__builtin_expect"
            | b"__builtin_unreachable"
            | b"__builtin_offsetof"
            | b"__builtin_va_start"
            | b"__builtin_va_end"
            | b"__builtin_va_arg"
            | b"sizeof"
            | b"alignof"
            | b"_Alignof"
            | b"typeof"
            | b"decltype"
            | b"static_assert"
            | b"_Static_assert"
    )
}
