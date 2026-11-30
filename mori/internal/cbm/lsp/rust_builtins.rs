//! Builtin name classification for Rust LSP type inference and call resolution.

use std::ffi::{CStr, c_char};

/// # Safety
/// A non-null name must point to a live NUL-terminated string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_is_primitive(name: *const c_char) -> bool {
    // SAFETY: The caller supplies a C string, and the null check guards the read.
    !name.is_null() && is_primitive(unsafe { CStr::from_ptr(name) }.to_bytes())
}

pub(super) fn is_primitive(name: &[u8]) -> bool {
    matches!(
        name,
        b"i8"
            | b"i16"
            | b"i32"
            | b"i64"
            | b"i128"
            | b"isize"
            | b"u8"
            | b"u16"
            | b"u32"
            | b"u64"
            | b"u128"
            | b"usize"
            | b"f32"
            | b"f64"
            | b"bool"
            | b"char"
            | b"str"
            | b"()"
            | b"!"
    )
}

/// # Safety
/// A non-null name must point to a live NUL-terminated string.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_is_void_macro(
    name: *const c_char,
) -> bool {
    // SAFETY: The caller supplies a C string, and the null check guards the read.
    !name.is_null()
        && matches!(
            unsafe { CStr::from_ptr(name) }.to_bytes(),
            b"println"
                | b"print"
                | b"eprintln"
                | b"eprint"
                | b"panic"
                | b"unimplemented"
                | b"todo"
                | b"unreachable"
                | b"assert"
                | b"assert_eq"
                | b"assert_ne"
                | b"debug_assert"
                | b"debug_assert_eq"
                | b"debug_assert_ne"
                | b"writeln"
                | b"write"
        )
}

/// # Safety
/// A non-null name must point to a live NUL-terminated string.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_is_string_macro(
    name: *const c_char,
) -> bool {
    // SAFETY: The caller supplies a C string, and the null check guards the read.
    !name.is_null()
        && matches!(
            unsafe { CStr::from_ptr(name) }.to_bytes(),
            b"format" | b"concat" | b"stringify" | b"env" | b"include_str"
        )
}

/// # Safety
/// A non-null name must point to a live NUL-terminated string.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_is_prelude_trait_method(
    name: *const c_char,
) -> bool {
    // SAFETY: The caller supplies a C string, and the null check guards the read.
    !name.is_null()
        && matches!(
            unsafe { CStr::from_ptr(name) }.to_bytes(),
            b"clone"
                | b"default"
                | b"eq"
                | b"ne"
                | b"cmp"
                | b"partial_cmp"
                | b"lt"
                | b"le"
                | b"gt"
                | b"ge"
                | b"hash"
                | b"fmt"
                | b"to_string"
                | b"from"
                | b"into"
                | b"try_from"
                | b"try_into"
                | b"as_ref"
                | b"as_mut"
                | b"borrow"
                | b"borrow_mut"
                | b"deref"
                | b"deref_mut"
                | b"drop"
                | b"next"
                | b"iter"
                | b"iter_mut"
                | b"into_iter"
                | b"map"
                | b"filter"
                | b"fold"
                | b"for_each"
                | b"collect"
                | b"count"
                | b"sum"
                | b"max"
                | b"min"
                | b"any"
                | b"all"
                | b"find"
                | b"position"
                | b"enumerate"
                | b"zip"
                | b"chain"
                | b"take"
                | b"skip"
                | b"rev"
                | b"cloned"
                | b"copied"
                | b"by_ref"
                | b"step_by"
                | b"flat_map"
                | b"flatten"
                | b"filter_map"
                | b"peekable"
                | b"poll"
        )
}
