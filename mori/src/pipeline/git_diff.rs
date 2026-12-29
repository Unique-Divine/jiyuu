//! Parse the name-status and zero-context diff output used by Mori.

use crate::ffi_output;
use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr;

const PATH_SIZE: usize = 512;

#[repr(C)]
#[derive(Clone, Copy)]
struct ChangedFile {
    status: [u8; 4],
    path: [u8; PATH_SIZE],
    old_path: [u8; PATH_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ChangedHunk {
    pub(crate) path: [u8; PATH_SIZE],
    pub(crate) start_line: c_int,
    pub(crate) end_line: c_int,
}

pub(super) fn is_trackable_file(path: &[u8]) -> bool {
    let prefixes: &[&[u8]] = &[
        b".git/",
        b"node_modules/",
        b"vendor/",
        b"__pycache__/",
        b".cache/",
    ];
    let suffixes: &[&[u8]] = &[
        b".lock",
        b".sum",
        b".min.js",
        b".min.css",
        b".map",
        b".wasm",
        b".png",
        b".jpg",
        b".gif",
        b".ico",
        b".svg",
    ];
    let base = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    !prefixes.iter().any(|prefix| path.starts_with(prefix))
        && !matches!(base, b"package-lock.json" | b"pnpm-lock.yaml")
        && !suffixes.iter().any(|suffix| path.ends_with(suffix))
}

fn path_field(path: &[u8]) -> [u8; PATH_SIZE] {
    let mut field = [0; PATH_SIZE];
    let len = path.len().min(PATH_SIZE - 1);
    field[..len].copy_from_slice(&path[..len]);
    field
}

fn decimal(value: &[u8]) -> c_int {
    // Input comes from a C string and has no embedded NUL.
    let value = CString::new(value).expect("range has no embedded NUL");
    unsafe {
        libc::strtol(ffi_output::c_str(&value), ptr::null_mut(), 10) as c_int
    }
}

fn parse_range(range: &[u8]) -> (c_int, c_int) {
    match range.iter().position(|&byte| byte == b',') {
        Some(comma) => (
            decimal(&range[..comma.min(31)]),
            decimal(&range[comma + 1..]),
        ),
        None => (decimal(range), 1),
    }
}

fn name_status(line: &[u8]) -> Option<ChangedFile> {
    let line = &line[..line.len().min(1535)];
    let mut columns = line.splitn(3, |&byte| byte == b'\t');
    let status = columns.next()?.first().copied().unwrap_or_default();
    let first_path = columns.next()?;
    let (path, old_path) = if status == b'R' {
        (columns.next().unwrap_or(first_path), first_path)
    } else {
        (first_path, &[][..])
    };
    let truncated = &path[..path.len().min(PATH_SIZE - 1)];
    is_trackable_file(truncated).then(|| ChangedFile {
        status: [status, 0, 0, 0],
        path: path_field(truncated),
        old_path: path_field(old_path),
    })
}

pub(crate) fn hunks(
    mut remaining: &[u8],
) -> impl Iterator<Item = ChangedHunk> + '_ {
    let mut current_file = &[][..];
    std::iter::from_fn(move || {
        while !remaining.is_empty() {
            let rest = remaining;
            let (line, tail) = match rest.iter().position(|&byte| byte == b'\n')
            {
                Some(end) => (&rest[..end], &rest[end + 1..]),
                None => (rest, &[][..]),
            };
            remaining = tail;
            if let Some(file) =
                line.strip_prefix(b"+++ b/").filter(|file| !file.is_empty())
            {
                current_file = &file[..file.len().min(PATH_SIZE - 1)];
                continue;
            }
            if !line.starts_with(b"@@") || current_file.is_empty() {
                continue;
            }
            let Some(plus) = line.iter().position(|&byte| byte == b'+') else {
                continue;
            };
            let start = plus + 1;
            // The C parser searches for the closing marker in the entire
            // remaining output, including later lines of a malformed diff.
            let range = &rest[start..];
            let len = range
                .windows(3)
                .position(|part| part == b" @@")
                .unwrap_or(line.len() - start);
            let (start_line, count) = parse_range(&range[..len.min(63)]);
            if start_line > 0 && is_trackable_file(current_file) {
                return Some(ChangedHunk {
                    path: path_field(current_file),
                    start_line,
                    end_line: start_line
                        .wrapping_add(count)
                        .wrapping_sub(1)
                        .max(start_line),
                });
            }
        }
        None
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_is_trackable_file(path: *const c_char) -> bool {
    !path.is_null()
        && is_trackable_file(unsafe { CStr::from_ptr(path) }.to_bytes())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_parse_range(
    range: *const c_char,
    out_start: *mut c_int,
    out_count: *mut c_int,
) {
    let (start, count) =
        parse_range(unsafe { CStr::from_ptr(range) }.to_bytes());
    unsafe {
        ffi_output::write(out_start, start);
        ffi_output::write(out_count, count);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_parse_name_status(
    output: *const c_char,
    out: *mut ChangedFile,
    max_out: c_int,
) -> c_int {
    if output.is_null() || out.is_null() || max_out <= 0 {
        return 0;
    }
    let records = unsafe { CStr::from_ptr(output) }
        .to_bytes()
        .split(|&byte| byte == b'\n')
        .filter_map(name_status)
        .take(max_out as usize);
    let mut count = 0;
    for record in records {
        unsafe { ffi_output::write(out.add(count), record) };
        count += 1;
    }
    count as c_int
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_parse_hunks(
    output: *const c_char,
    out: *mut ChangedHunk,
    max_out: c_int,
) -> c_int {
    if output.is_null() || out.is_null() || max_out <= 0 {
        return 0;
    }
    let mut count = 0;
    for record in hunks(unsafe { CStr::from_ptr(output) }.to_bytes())
        .take(max_out as usize)
    {
        unsafe { ffi_output::write(out.add(count), record) };
        count += 1;
    }
    count as c_int
}
