//! Persist and read the names in a rejected C# scope.

use super::super::{
    NAME_CAPACITY, identifier, scope_field, scope_lines, write_string,
};
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

const MARKER: &[u8] = b"cs1\n!\trejected\n";
const MEM_CLASS_OTHER: c_int = 0;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
}

fn scope_name(name: &[u8]) -> bool {
    name.len() < NAME_CAPACITY && identifier(name)
}

fn rejected_names(scope: &[u8]) -> impl Iterator<Item = &[u8]> {
    scope_lines(scope)
        .filter_map(|line| match line {
            [b'T', b'\t', ..] => scope_field(line, 6),
            [b'Q', b'\t', ..] => scope_field(line, 1),
            _ => None,
        })
        .filter(|name| scope_name(name))
}

fn valid_records(records: &[u8]) -> bool {
    records.split_inclusive(|&byte| byte == b'\n').all(|line| {
        line.strip_prefix(b"Q\t")
            .and_then(|name| name.strip_suffix(b"\n"))
            .is_some_and(scope_name)
    })
}

pub(super) unsafe fn is_rejected_scope(scope: *const c_char) -> bool {
    if scope.is_null() {
        return false;
    }
    // SAFETY: The scope is NUL-terminated. Every marker byte is nonzero,
    // so a mismatch stops the walk at or before the terminator.
    if !MARKER
        .iter()
        .enumerate()
        .all(|(i, &byte)| unsafe { scope.add(i).cast::<u8>().read() == byte })
    {
        return false;
    }
    let records = unsafe { CStr::from_ptr(scope.add(MARKER.len())) };
    valid_records(records.to_bytes())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_rejected_scope(
    scope: *const c_char,
) -> *mut c_char {
    // SAFETY: The rejected_scope hook receives a NUL-terminated scope.
    let scope = unsafe { CStr::from_ptr(scope) }.to_bytes();
    // Each output record fits in its input line. Allow one extra newline
    // for an unterminated final input line, plus the C string terminator.
    let capacity = MARKER.len() + scope.len() + 2;
    let output = unsafe { cbm_alloc(MEM_CLASS_OTHER, capacity) }.cast::<u8>();
    if output.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The allocator returned storage for capacity bytes. Initialize
    // the bytes exposed to C and leave the unused tail unobserved.
    let write = |offset: usize, bytes: &[u8]| unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            output.add(offset),
            bytes.len(),
        );
    };
    write(0, MARKER);
    let mut offset = MARKER.len();
    for name in rejected_names(scope) {
        write(offset, b"Q\t");
        write(offset + 2, name);
        offset += 2 + name.len();
        write(offset, b"\n");
        offset += 1;
    }
    write(offset, b"\0");
    ffi_output::bytes(unsafe { slice::from_raw_parts(output, offset + 1) });
    output.cast()
}

pub(super) unsafe fn quarantine_refused(
    scope: *const c_char,
    work: *mut c_void,
    quarantine: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
) -> bool {
    // SAFETY: The resolver provides the rejected blob and a live callback.
    let scope = unsafe { CStr::from_ptr(scope) }.to_bytes();
    let mut buffer = [0; NAME_CAPACITY];
    for name in rejected_names(scope) {
        write_string(&mut buffer, name);
        let name = CStr::from_bytes_with_nul(&buffer[..=name.len()])
            .expect("a name from a scope string contains no NUL");
        if !unsafe { quarantine(work, ffi_output::c_str(name)) } {
            return false;
        }
    }
    true
}
