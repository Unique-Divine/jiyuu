//! Track function-pointer targets by C or C++ lexical scope.

use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use crate::ffi_output::{write, written};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};
use crate::ts_symbols::{Scope, cbm_scope_lookup_local};

/// Matches `CBMCLSPFunctionPointers`. The arena owns the three arrays.
#[repr(C)]
struct FunctionPointers {
    names: *mut *const c_char,
    targets: *mut *const c_char,
    scopes: *mut *const Scope,
    count: c_int,
    capacity: c_int,
}

/// C lends writable table state with an initialized prefix of `count` rows.
/// The arena and any non-null strings and scope must be valid for the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_add_fp_target(
    arena: *mut Arena,
    bindings: &mut FunctionPointers,
    scope: *const Scope,
    name: *const c_char,
    target: *const c_char,
) {
    let count = bindings.count as usize;
    // SAFETY: C supplies live table storage and strings. The arena allocates
    // distinct aligned buffers and keeps old allocations alive.
    unsafe {
        if bindings.count >= bindings.capacity {
            let new_capacity = if bindings.capacity == 0 {
                16
            } else {
                let Some(doubled) = bindings.capacity.checked_mul(2) else {
                    return;
                };
                doubled
            };
            let Some(bytes) =
                (new_capacity as usize).checked_mul(size_of::<*const c_char>())
            else {
                return;
            };
            let names = cbm_arena_alloc(arena, bytes).cast::<*const c_char>();
            let targets = cbm_arena_alloc(arena, bytes).cast::<*const c_char>();
            let scopes = cbm_arena_alloc(arena, bytes).cast::<*const Scope>();
            if names.is_null() || targets.is_null() || scopes.is_null() {
                return;
            }
            if !bindings.names.is_null() && count > 0 {
                ptr::copy_nonoverlapping(bindings.names, names, count);
                ptr::copy_nonoverlapping(bindings.targets, targets, count);
                ptr::copy_nonoverlapping(bindings.scopes, scopes, count);
                written(names, count);
                written(targets, count);
                written(scopes, count);
            }
            write(&mut bindings.names, names);
            write(&mut bindings.targets, targets);
            write(&mut bindings.scopes, scopes);
            write(&mut bindings.capacity, new_capacity);
        }
        let stored_name = cbm_arena_strdup(arena, name).cast_const();
        let stored_target = cbm_arena_strdup(arena, target).cast_const();
        write(bindings.names.add(count), stored_name);
        write(bindings.targets.add(count), stored_target);
        write(bindings.scopes.add(count), scope);
        let next_count = bindings.count + 1;
        write(&mut bindings.count, next_count);
    }
}

/// C lends writable target entries and the live lexical scope chain.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_update_fp_target(
    arena: *mut Arena,
    bindings: &mut FunctionPointers,
    scope: *const Scope,
    name: *const c_char,
    target: *const c_char,
) {
    // SAFETY: C supplies live table entries and NUL-terminated strings.
    unsafe {
        let index = cbm_rust_c_find_fp_binding_index(
            bindings.names,
            bindings.scopes,
            bindings.count,
            scope,
            name,
        );
        if index >= 0 {
            // Null records an unknown target on the visible binding.
            let stored_target = cbm_arena_strdup(arena, target).cast_const();
            write(bindings.targets.add(index as usize), stored_target);
        }
    }
}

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
