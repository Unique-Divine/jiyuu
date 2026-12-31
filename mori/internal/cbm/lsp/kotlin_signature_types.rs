//! Resolve type text carried by Kotlin's cross-file definition rows.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_member_lookup::kt_join_dot;
use crate::native_type_registry::cbm_arena_strndup;

/// The full name of a library type that every file sees. A class of the project with such a
/// name has its package already.
fn builtin(name: &[u8]) -> Option<&'static CStr> {
    Some(match name {
        b"String" => c"kotlin.String",
        b"Int" | b"Integer" => c"kotlin.Int",
        b"Long" => c"kotlin.Long",
        b"Float" => c"kotlin.Float",
        b"Double" => c"kotlin.Double",
        b"Boolean" | b"Bool" => c"kotlin.Boolean",
        b"Char" | b"Character" => c"kotlin.Char",
        b"Byte" => c"kotlin.Byte",
        b"Short" => c"kotlin.Short",
        b"Unit" | b"Void" | b"void" => c"kotlin.Unit",
        b"Any" | b"Object" => c"kotlin.Any",
        b"Array" => c"kotlin.Array",
        b"Sequence" => c"kotlin.sequences.Sequence",
        b"Iterable" => c"kotlin.collections.Iterable",
        b"Collection" => c"kotlin.collections.Collection",
        b"MutableCollection" => c"kotlin.collections.MutableCollection",
        b"List" => c"kotlin.collections.List",
        b"MutableList" => c"kotlin.collections.MutableList",
        b"ArrayList" => c"kotlin.collections.ArrayList",
        b"Set" => c"kotlin.collections.Set",
        b"MutableSet" => c"kotlin.collections.MutableSet",
        b"HashSet" => c"kotlin.collections.HashSet",
        b"LinkedHashSet" => c"kotlin.collections.LinkedHashSet",
        b"Map" => c"kotlin.collections.Map",
        b"MutableMap" => c"kotlin.collections.MutableMap",
        b"HashMap" => c"kotlin.collections.HashMap",
        b"LinkedHashMap" => c"kotlin.collections.LinkedHashMap",
        b"Iterator" => c"kotlin.collections.Iterator",
        _ => return None,
    })
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

// The text and any package names are live C strings. The arena owns the type.
unsafe fn named(
    arena: *mut c_void,
    text: *const c_char,
    namespace: *const c_char,
    module: *const c_char,
) -> Type {
    unsafe {
        let name = CStr::from_ptr(text).to_bytes();
        let qualified = if let Some(builtin) = builtin(name) {
            builtin.as_ptr()
        } else if name.contains(&b'.') {
            text
        } else if !namespace.is_null() && *namespace != 0 {
            kt_join_dot(arena, namespace, text)
        } else if !module.is_null() && *module != 0 {
            kt_join_dot(arena, module, text)
        } else {
            text
        };
        cbm_type_named(arena, qualified)
    }
}

/// # Safety
///
/// The arena is live. Non-null text, namespace, and module are C strings
/// and stay live during the call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_signature_parse_type(
    arena: *mut c_void,
    text: *const c_char,
    namespace: *const c_char,
    module: *const c_char,
) -> Type {
    if text.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    // SAFETY: The caller lends a valid C string. The arena copy gives the
    // normalized name a terminator without modifying the original row.
    unsafe {
        let bytes = CStr::from_ptr(text).to_bytes();
        let start = bytes
            .iter()
            .position(|&byte| !space(byte))
            .unwrap_or(bytes.len());
        let mut end = bytes
            .iter()
            .rposition(|&byte| !space(byte))
            .map_or(start, |end| end + 1);
        while end > start && bytes[end - 1] == b'?' {
            end -= 1;
        }
        if let Some(generic) =
            bytes[start..end].iter().position(|&byte| byte == b'<')
        {
            end = start + generic;
        }
        if start == end {
            return cbm_type_unknown();
        }
        let clean =
            cbm_arena_strndup(arena.cast(), text.add(start), end - start);
        if clean.is_null() {
            return cbm_type_unknown();
        }
        named(arena, clean, namespace, module)
    }
}

/// # Safety
///
/// Non-null arguments must lend a live arena and C strings. The result is
/// owned by the arena when the row has a return type.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_cross_return_type(
    arena: *mut c_void,
    text: *const c_char,
    namespace: *const c_char,
) -> Type {
    if arena.is_null() || text.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the row and arena. Return types use the
    // first field up to a pipe and retain its original spelling.
    unsafe {
        let bytes = CStr::from_ptr(text).to_bytes();
        if bytes.is_empty() || bytes[0] == b'|' {
            return ptr::null();
        }
        let first = bytes
            .iter()
            .position(|&byte| byte == b'|')
            .map_or(text, |end| cbm_arena_strndup(arena.cast(), text, end));
        if first.is_null() {
            return ptr::null();
        }
        named(arena, first, namespace, ptr::null())
    }
}
