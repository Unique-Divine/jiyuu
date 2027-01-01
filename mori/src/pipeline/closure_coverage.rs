//! Shape the closure coverage payload before the native publisher stores it.

use crate::delta_rows_ffi::bytes;
use crate::file_access::coverage_kind;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use std::ffi::{CStr, c_char, c_int};
use std::mem::{MaybeUninit, size_of};
use std::slice;

#[derive(Clone, Copy)]
#[repr(C)]
struct Row {
    path: *const c_char,
    kind: *const c_char,
    detail: *const c_char,
}

#[repr(C)]
struct FileError {
    path: *const c_char,
    reason: *const c_char,
    phase: *const c_char,
}

#[repr(C)]
struct IgnoredFile {
    path: *const c_char,
    reason: *const c_char,
}

#[repr(C)]
struct Input {
    stale: *const HashTable,
    old_rows: *const Row,
    old_count: c_int,
    errors: *const FileError,
    error_count: c_int,
    unresolved: *const Row,
    unresolved_count: c_int,
    excluded: *const *const c_char,
    excluded_count: c_int,
    ignored: *const IgnoredFile,
    ignored_count: c_int,
    ignored_total: c_int,
    current_complete: bool,
    retained_complete: bool,
}

#[repr(C)]
struct Payload {
    recording_status: *const c_char,
    count: c_int,
    unresolved_complete: bool,
}

unsafe fn native_slice<'a, T>(ptr: *const T, count: c_int) -> Option<&'a [T]> {
    let count = usize::try_from(count).ok()?;
    if count == 0 {
        return Some(&[]);
    }
    if ptr.is_null() || count > isize::MAX as usize / size_of::<T>() {
        return None;
    }
    // SAFETY: The native caller lends an initialized array of this count
    // and keeps it alive during the synchronous build.
    Some(unsafe { slice::from_raw_parts(ptr, count) })
}

unsafe fn fill(input: &Input, rows: &mut [MaybeUninit<Row>]) -> Option<c_int> {
    // SAFETY: C borrows these inputs from the live run. Each array outlives
    // this call and none aliases the output allocation.
    let (old, errors, unresolved, excluded, ignored) = unsafe {
        (
            native_slice(input.old_rows, input.old_count)?,
            native_slice(input.errors, input.error_count)?,
            native_slice(input.unresolved, input.unresolved_count)?,
            native_slice(input.excluded, input.excluded_count)?,
            native_slice(input.ignored, input.ignored_count)?,
        )
    };
    let cap = [
        old.len(),
        errors.len(),
        unresolved.len(),
        excluded.len(),
        ignored.len(),
    ]
    .into_iter()
    .try_fold(0_usize, usize::checked_add)?;
    if cap > rows.len() || c_int::try_from(cap).is_err() {
        return None;
    }

    let mut count = 0;
    let mut append = |row| {
        rows[count].write(row);
        count += 1;
    };
    for row in old {
        // SAFETY: Non-null kinds and paths are borrowed, NUL-terminated C strings.
        // The optional native stale table stays live for this lookup.
        let by_design = !row.kind.is_null()
            && unsafe { CStr::from_ptr(row.kind) }
                .to_bytes()
                .starts_with(b"not_indexed");
        if !by_design
            && !row.path.is_null()
            && unsafe { cbm_ht_get(input.stale, row.path) }.is_null()
        {
            append(*row);
        }
    }
    for error in errors {
        append(Row {
            path: error.path,
            kind: error.phase,
            detail: error.reason,
        });
    }
    for row in unresolved {
        append(*row);
    }
    for &path in excluded {
        append(Row {
            path,
            kind: c"not_indexed_dir".as_ptr(),
            detail: c"excluded subtree".as_ptr(),
        });
    }
    for row in ignored {
        append(Row {
            path: row.path,
            // SAFETY: C lends the reason, which can be null.
            kind: coverage_kind(unsafe { bytes(row.reason) }).as_ptr(),
            detail: row.reason,
        });
    }
    c_int::try_from(count).ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_coverage_build(
    input: &Input,
    rows: *mut MaybeUninit<Row>,
    capacity: usize,
    rows_available: bool,
    output: *mut Payload,
) {
    let count = if !rows_available {
        None
    } else if capacity == 0 {
        Some(0)
    } else if rows.is_null() || capacity > isize::MAX as usize / size_of::<Row>()
    {
        None
    } else {
        // SAFETY: The space is C-owned, writable for capacity rows and can be
        // uninitialized. C retains ownership of the array and all strings.
        unsafe { fill(input, slice::from_raw_parts_mut(rows, capacity)) }
    };
    let recording_status = if count.is_none() {
        c"unavailable"
    } else if input.ignored_total > input.ignored_count {
        c"truncated"
    } else {
        c"complete"
    };
    // SAFETY: C provides a writable output slot that may be uninitialized.
    unsafe {
        output.write(Payload {
            recording_status: recording_status.as_ptr(),
            count: count.unwrap_or(0),
            unresolved_complete: count.is_some()
                && input.current_complete
                && input.retained_complete,
        });
    }
}
