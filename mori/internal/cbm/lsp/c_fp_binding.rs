//! Select the function-pointer state visible at a C or C++ lexical scope.

use std::ffi::{CStr, c_char, c_int};

use crate::ts_symbols::{Scope, cbm_scope_lookup_local};

/// C lends both arrays of `count` initialized entries and the live scope chain.
/// Non-null strings are NUL-terminated.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_find_fp_binding_index(
    names: *const *const c_char,
    scopes: *const *const Scope,
    count: c_int,
    current_scope: *const Scope,
    name: *const c_char,
) -> c_int {
    if name.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: The caller supplies both arrays, the strings, and the live scopes.
    unsafe {
        let name_text = CStr::from_ptr(name);
        for index in (0..count).rev() {
            let spelling = names.add(index as usize).read();
            if spelling.is_null() || CStr::from_ptr(spelling) != name_text {
                continue;
            }
            let binding_scope = scopes.add(index as usize).read();
            let mut scope = current_scope;
            while !scope.is_null() {
                if scope == binding_scope {
                    return index;
                }
                // An ordinary declaration in this frame can hide an outer
                // target even when it has no function-pointer state of its own.
                if !cbm_scope_lookup_local(scope, name).is_null() {
                    return -1;
                }
                scope = (*scope).parent;
            }
        }
    }
    -1
}
