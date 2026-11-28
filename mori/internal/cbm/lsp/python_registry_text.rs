//! Decode the serialized Python type metadata used by cross-file registries.

use std::alloc::Layout;
use std::ffi::{CStr, c_char};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::node_helpers::cbm_arena_strndup;

type Names = *mut *const c_char;
type Types = *mut Type;

unsafe fn arena_array<T>(arena: *mut Arena, count: usize) -> *mut T {
    let Ok(layout) = Layout::array::<T>(count) else {
        return ptr::null_mut();
    };
    // SAFETY: The caller supplies a live arena. All uses allocate pointers.
    unsafe { cbm_arena_alloc(arena, layout.size()).cast() }
}

unsafe fn split_pipe(
    arena: *mut Arena,
    text: *const c_char,
) -> Option<(*mut *mut c_char, usize)> {
    if text.is_null() {
        return None;
    }
    // SAFETY: The caller supplies a live C string and arena.
    let text = unsafe { CStr::from_ptr(text) }.to_bytes();
    if text.is_empty() {
        return None;
    }

    let parts = text.split(|&byte| byte == b'|');
    let count = parts.clone().count();
    // SAFETY: There is one slot per part plus a null terminator.
    let rows = unsafe { arena_array::<*mut c_char>(arena, count + 1) };
    if rows.is_null() {
        return None;
    }
    // SAFETY: Each part borrows the input C string. The arena owns the copies.
    unsafe {
        for (i, part) in parts.enumerate() {
            let row = cbm_arena_strndup(
                arena.cast(),
                part.as_ptr().cast(),
                part.len(),
            );
            if row.is_null() {
                return None;
            }
            rows.add(i).write(row);
        }
        rows.add(count).write(ptr::null_mut());
        ffi_output::written(rows, count + 1);
    }
    Some((rows, count))
}

/// # Safety
/// The arena stays live while C reads the returned list. A non-null input
/// points to a NUL-terminated string for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_split_pipe(
    arena: *mut Arena,
    text: *const c_char,
) -> Names {
    // SAFETY: The input and arena follow the split helper's requirements.
    unsafe { split_pipe(arena, text) }
        .map_or(ptr::null_mut(), |(rows, _)| rows.cast())
}

/// # Safety
/// The arena stays live while C reads the returned lists. A non-null input
/// points to a NUL-terminated string. Both output slots are writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_split_field_defs(
    arena: *mut Arena,
    text: *const c_char,
    names_out: *mut Names,
    types_out: *mut Types,
) {
    // SAFETY: The caller supplies writable slots and the live arena and text.
    unsafe {
        ffi_output::write(names_out, ptr::null_mut());
        ffi_output::write(types_out, ptr::null_mut());
        let Some((rows, count)) = split_pipe(arena, text) else {
            return;
        };
        let names = arena_array::<*const c_char>(arena, count + 1);
        let types = arena_array::<Type>(arena, count + 1);
        if names.is_null() || types.is_null() {
            return;
        }
        let mut kept = 0;
        for i in 0..count {
            let row = rows.add(i).read();
            let bytes = CStr::from_ptr(row).to_bytes();
            let Some(colon) = bytes.iter().position(|&byte| byte == b':') else {
                continue;
            };
            if colon == 0 || colon + 1 == bytes.len() {
                continue;
            }
            // Each row is our own arena copy. Keep its name in place.
            let separator = row.add(colon);
            separator.write(0);
            names.add(kept).write(row);
            types
                .add(kept)
                .write(cbm_type_named(arena.cast(), separator.add(1)));
            kept += 1;
        }
        if kept > 0 {
            names.add(kept).write(ptr::null());
            types.add(kept).write(ptr::null());
            ffi_output::written(names, kept + 1);
            ffi_output::written(types, kept + 1);
            ffi_output::write(names_out, names);
            ffi_output::write(types_out, types);
        }
    }
}
