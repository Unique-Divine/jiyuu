//! Assemble full-build coverage before the native publisher writes it.

use crate::delta_rows_ffi::bytes;
use crate::file_access::coverage_kind;
use std::ffi::{c_char, c_int};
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
    unresolved: *const Row,
    unresolved_count: c_int,
    errors: *const FileError,
    error_count: c_int,
    excluded: *const *const c_char,
    excluded_count: c_int,
    ignored: *const IgnoredFile,
    ignored_count: c_int,
    ignored_total: c_int,
    capture_failed: bool,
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
    // SAFETY: C lends an initialized array with this count for the call.
    Some(unsafe { slice::from_raw_parts(ptr, count) })
}

unsafe fn fill(input: &Input, rows: &mut [MaybeUninit<Row>]) -> Option<c_int> {
    // SAFETY: The arrays and their borrowed strings outlive the call. Only
    // the output array is writable, and it cannot overlap any input array.
    let (unresolved, errors, excluded, ignored) = unsafe {
        (
            native_slice(input.unresolved, input.unresolved_count)?,
            native_slice(input.errors, input.error_count)?,
            native_slice(input.excluded, input.excluded_count)?,
            native_slice(input.ignored, input.ignored_count)?,
        )
    };
    let count = [
        unresolved.len(),
        errors.len(),
        excluded.len(),
        ignored.len(),
    ]
    .into_iter()
    .try_fold(0_usize, usize::checked_add)?;
    let written = c_int::try_from(count).ok()?;
    if count > rows.len() {
        return None;
    }

    let ordered = unresolved
        .iter()
        .copied()
        .chain(errors.iter().map(|error| Row {
            path: error.path,
            kind: error.phase,
            detail: error.reason,
        }))
        .chain(excluded.iter().map(|&path| Row {
            path,
            kind: c"not_indexed_dir".as_ptr(),
            detail: c"excluded subtree".as_ptr(),
        }))
        .chain(ignored.iter().map(|file| Row {
            path: file.path,
            // SAFETY: C lends the reason, which can be null.
            kind: coverage_kind(unsafe { bytes(file.reason) }).as_ptr(),
            detail: file.reason,
        }));
    for (slot, row) in rows.iter_mut().zip(ordered) {
        slot.write(row);
    }
    Some(written)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_full_coverage_build(
    input: &Input,
    rows: *mut MaybeUninit<Row>,
    capacity: usize,
    available: bool,
    output: *mut Payload,
) {
    let count = if !available {
        None
    } else if capacity == 0 {
        Some(0)
    } else if rows.is_null() || capacity > isize::MAX as usize / size_of::<Row>()
    {
        None
    } else {
        // SAFETY: C owns writable, possibly uninitialized space for this
        // capacity. Only the prefix reported in the result is initialized.
        unsafe { fill(input, slice::from_raw_parts_mut(rows, capacity)) }
    };
    let recording_status = if count.is_none() {
        c"unavailable"
    } else if input.ignored_total > input.ignored_count {
        c"truncated"
    } else {
        c"complete"
    };
    // SAFETY: C lends one writable result slot that can be uninitialized.
    unsafe {
        output.write(Payload {
            recording_status: recording_status.as_ptr(),
            count: count.unwrap_or(0),
            unresolved_complete: count.is_some() && !input.capture_failed,
        });
    }
}
