//! Walk native registry layers in order, hiding rows owned by the head.

use std::ffi::{c_char, c_int, c_void};

use crate::native_type_registry::TypeRegistry;
use crate::registry_names::{cbm_registry_local_func, cbm_registry_local_type};
use crate::registry_overloads::cbm_registry_fallback;

type Next = unsafe extern "C" fn(*mut c_void) -> c_int;
type Reopen = unsafe extern "C" fn(*mut c_void, *const TypeRegistry);

unsafe extern "C" {
    fn cbm_registry_row_qn(
        registry: *const TypeRegistry,
        types: bool,
        row: c_int,
    ) -> *const c_char;
}

/// The caller lends the current layer, optional original head and cursor.
/// Both callbacks operate on that cursor, and a yielded index belongs to its
/// current layer. The registry arrays are stable throughout the walk.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_chain_next(
    mut registry: *const TypeRegistry,
    head: *const TypeRegistry,
    types: bool,
    cursor: *mut c_void,
    next: Next,
    reopen: Reopen,
) -> c_int {
    while !registry.is_null() {
        // SAFETY: The cursor is currently open on this registry.
        let row = unsafe { next(cursor) };
        if row >= 0 {
            if head.is_null() || registry == head {
                return row;
            }
            // SAFETY: The local callback returned a row in the current layer.
            let qn = unsafe { cbm_registry_row_qn(registry, types, row) };
            if qn.is_null() {
                return row;
            }
            // Look in the original head only. A middle row does not hide a
            // deeper row with the same name.
            // SAFETY: A non-null name and the original head are still live.
            let shadowed = unsafe {
                if types {
                    !cbm_registry_local_type(head, qn).is_null()
                } else {
                    !cbm_registry_local_func(head, qn).is_null()
                }
            };
            if !shadowed {
                return row;
            }
            continue;
        }
        // SAFETY: The exhausted layer belongs to the borrowed registry chain.
        registry = unsafe { cbm_registry_fallback(registry) };
        if !registry.is_null() {
            // SAFETY: The next layer is live and the cursor is writable.
            unsafe { reopen(cursor, registry) };
        }
    }
    -1
}
