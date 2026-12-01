//! Infer Kotlin stdlib return types when registration has only a method name.

use std::ffi::{CStr, c_char, c_void};

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};

fn returns_receiver(class: &[u8], method: &[u8]) -> bool {
    if matches!(
        class,
        b"kotlin.String"
            | b"java.lang.String"
            | b"kotlin.CharSequence"
            | b"kotlin.text.StringBuilder"
    ) && matches!(
        method,
        b"trim"
            | b"trimStart"
            | b"trimEnd"
            | b"trimIndent"
            | b"trimMargin"
            | b"uppercase"
            | b"lowercase"
            | b"replace"
            | b"padStart"
            | b"padEnd"
            | b"repeat"
            | b"removePrefix"
            | b"removeSuffix"
            | b"removeSurrounding"
            | b"replaceFirst"
            | b"reversed"
            | b"substring"
            | b"intern"
            | b"format"
            | b"plus"
            | b"subSequence"
    ) {
        return true;
    }
    if matches!(
        method,
        b"filter"
            | b"filterNot"
            | b"filterNotNull"
            | b"filterIndexed"
            | b"map"
            | b"mapNotNull"
            | b"mapIndexed"
            | b"flatMap"
            | b"sorted"
            | b"sortedBy"
            | b"sortedDescending"
            | b"sortedByDescending"
            | b"sortedWith"
            | b"reversed"
            | b"distinct"
            | b"distinctBy"
            | b"take"
            | b"takeLast"
            | b"takeWhile"
            | b"takeLastWhile"
            | b"drop"
            | b"dropLast"
            | b"dropWhile"
            | b"dropLastWhile"
            | b"shuffled"
            | b"asReversed"
            | b"toList"
            | b"toMutableList"
            | b"ifEmpty"
    ) && [
        b".List".as_slice(),
        b".MutableList",
        b".Iterable",
        b".Collection",
    ]
    .iter()
    .any(|part| class.windows(part.len()).any(|window| window == *part))
    {
        return true;
    }
    matches!(method, b"add" | b"append" | b"with" | b"set")
}

/// # Safety
///
/// The caller lends the arena and any non-null arguments are live C strings.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_stdlib_method_return_type(
    arena: *mut c_void,
    class: *const c_char,
    method: *const c_char,
    qualified: *const c_char,
) -> Type {
    if class.is_null() || method.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    // SAFETY: Both pointers are non-null and borrow the caller's C strings.
    let (class, method) =
        unsafe { (CStr::from_ptr(class), CStr::from_ptr(method)) };
    let method = method.to_bytes();
    let name = if returns_receiver(class.to_bytes(), method) {
        class
    } else {
        match method {
            b"toRegex" => {
                // SAFETY: A non-null target is the caller's live C string.
                if !qualified.is_null()
                    && unsafe { CStr::from_ptr(qualified) }
                        == c"kotlin.text.toRegex"
                {
                    c"kotlin.text.Regex"
                } else {
                    c"kotlin.String"
                }
            }
            b"toString" | b"joinToString" | b"toLowerCase" | b"toUpperCase" => {
                c"kotlin.String"
            }
            b"size" | b"length" | b"count" | b"indexOf" | b"lastIndexOf"
            | b"compareTo" | b"hashCode" | b"code" | b"sum" | b"sumOf"
            | b"sumBy" => c"kotlin.Int",
            b"isEmpty" | b"isNotEmpty" | b"isBlank" | b"isNotBlank"
            | b"contains" | b"containsAll" | b"containsKey"
            | b"containsValue" | b"startsWith" | b"endsWith" | b"equals"
            | b"any" | b"all" | b"none" | b"matches" | b"isDigit"
            | b"isLetter" | b"isWhitespace" | b"isFile" | b"isDirectory"
            | b"exists" => c"kotlin.Boolean",
            _ => return unsafe { cbm_type_unknown() },
        }
    };
    // SAFETY: The caller lends the arena and the constructor copies the name.
    unsafe { cbm_type_named(arena, name.as_ptr()) }
}
