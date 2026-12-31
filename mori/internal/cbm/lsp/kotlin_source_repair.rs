//! Source repairs for Kotlin grammar recovery in the per-file resolver.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ops::Range;
use std::{ptr, slice};

use crate::native_type_registry::{Arena, cbm_arena_alloc};

const MAX_EDITS: usize = 64;
type Insertion = (usize, &'static [u8]);

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    // The C substring checks stop at an embedded NUL.
    haystack
        .split(|&byte| byte == 0)
        .next()
        .is_some_and(|text| {
            text.windows(needle.len()).any(|window| window == needle)
        })
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

fn horizontal_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'`')
}

fn skip_while(
    source: &[u8],
    mut pos: usize,
    test: impl Fn(u8) -> bool,
) -> usize {
    while source.get(pos).copied().is_some_and(&test) {
        pos += 1;
    }
    pos
}

fn skip_balanced(source: &[u8], mut pos: usize, open: u8, close: u8) -> usize {
    let mut depth = 0;
    while let Some(&byte) = source.get(pos) {
        pos += 1;
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
    }
    pos
}

fn skip_literal_or_comment(source: &[u8], pos: usize) -> Option<usize> {
    let tail = &source[pos..];
    if tail.starts_with(b"//") {
        return Some(skip_while(source, pos, |byte| byte != b'\n'));
    }
    if tail.starts_with(b"/*") {
        return Some(
            tail[2..]
                .windows(2)
                .position(|pair| pair == b"*/")
                .map_or(source.len(), |close| pos + close + 4),
        );
    }
    if tail.starts_with(b"\"") {
        let mut end = pos + 1;
        while let Some(&byte) = source.get(end) {
            end += 1;
            if byte == b'"' {
                break;
            }
            if byte == b'\\' && end < source.len() {
                end += 1;
            }
        }
        return Some(end);
    }
    None
}

fn keyword(source: &[u8], pos: usize, spelling: &[u8]) -> bool {
    source[pos..].starts_with(spelling)
        && source.get(pos + spelling.len()).copied().is_some_and(space)
        && (pos == 0 || !source[pos - 1].is_ascii_alphanumeric())
}

fn collect_unit_insertions(source: &[u8], insertions: &mut Vec<Insertion>) {
    let mut interface_braces = Vec::with_capacity(16);
    let (mut interface_depth, mut brace_depth) = (0, 0);
    let mut pos = 0;
    while pos < source.len() {
        if let Some(end) = skip_literal_or_comment(source, pos) {
            pos = end;
            continue;
        }
        if keyword(source, pos, b"interface") {
            pos = skip_while(source, pos + 9, |byte| {
                !matches!(byte, b'{' | b';' | b'\n')
            });
            if source.get(pos) == Some(&b'{') {
                if interface_braces.len() < 16 {
                    interface_braces.push(brace_depth);
                }
                interface_depth += 1;
                brace_depth += 1;
                pos += 1;
            }
            continue;
        }
        match source[pos] {
            b'{' => brace_depth += 1,
            b'}' => {
                brace_depth -= 1;
                if interface_braces.last() == Some(&brace_depth) {
                    interface_braces.pop();
                    interface_depth -= 1;
                }
            }
            b'f' if interface_depth > 0 && keyword(source, pos, b"fun") => {
                let start = skip_while(source, pos + 3, space);
                let mut end = skip_while(source, start, identifier);
                if source.get(end) == Some(&b'<') {
                    end = skip_balanced(source, end, b'<', b'>');
                }
                end = skip_while(source, end, space);
                if source.get(end) == Some(&b'(') {
                    let insertion = skip_balanced(source, end, b'(', b')');
                    pos = skip_while(source, insertion, horizontal_space);
                    if !matches!(source.get(pos), Some(b':' | b'=' | b'{'))
                        && insertions.len() < MAX_EDITS
                    {
                        insertions.push((insertion, b": Unit"));
                    }
                    continue;
                }
            }
            _ => {}
        }
        pos += 1;
    }
}

fn collect_receiver_cuts(source: &[u8]) -> Vec<Range<usize>> {
    let mut cuts = Vec::new();
    let mut pos = 0;
    while pos < source.len().saturating_sub(4) {
        if let Some(end) = skip_literal_or_comment(source, pos) {
            pos = end;
            continue;
        }
        if pos > 0 && source[pos..].starts_with(b".()") {
            let mut end = pos - 1;
            while end > 0 && horizontal_space(source[end]) {
                end -= 1;
            }
            let end = end + 1;
            let mut start = end;
            while start > 0 && identifier(source[start - 1]) {
                start -= 1;
            }
            let arrow = skip_while(source, pos + 3, horizontal_space);
            if start < end && source[arrow..].starts_with(b"->") {
                if cuts.len() < MAX_EDITS {
                    cuts.push(start..pos + 1);
                }
                pos += 3;
                continue;
            }
        }
        pos += 1;
    }
    cuts
}

/// Whether the colon follows the name or the constructor parameters of a class or an
/// object, as in `class Child(val name: String) : Base {`. The colon of a return type
/// or of a property does not.
fn follows_class_header(source: &[u8], colon: usize) -> bool {
    let head = source[..colon].trim_ascii_end();
    let mut end = head.len();
    if head.ends_with(b")") {
        let mut depth = 0;
        let open = head.iter().rposition(|&byte| {
            depth += i32::from(byte == b')') - i32::from(byte == b'(');
            depth == 0
        });
        let Some(open) = open else {
            return false;
        };
        end = open;
    }
    let line = head[..end]
        .rsplit(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    line.rsplit(|&byte| !identifier(byte))
        .find_map(|word| match word {
            b"class" | b"object" | b"constructor" => Some(true),
            b"interface" | b"fun" | b"val" | b"var" => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

fn collect_delegation_insertions(
    source: &[u8],
    insertions: &mut Vec<Insertion>,
) {
    let mut pos = 0;
    let allowed_space = |byte| matches!(byte, b' ' | b'\t' | b'\n');
    while pos < source.len() {
        if let Some(end) = skip_literal_or_comment(source, pos) {
            pos = end;
            continue;
        }
        if source[pos] == b':'
            && source.get(pos + 1).copied().is_some_and(allowed_space)
        {
            let start = skip_while(source, pos + 1, allowed_space);
            let mut end = skip_while(source, start, |byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.')
            });
            if source.get(end) == Some(&b'<') {
                end = skip_balanced(source, end, b'<', b'>');
            }
            end = skip_while(source, end, allowed_space);
            if source.get(end) == Some(&b'(') {
                pos = end;
                continue;
            }
            if source.get(end) == Some(&b'{')
                && follows_class_header(source, pos)
            {
                if insertions.len() < MAX_EDITS {
                    insertions.push((end, b"()"));
                }
                pos = end;
                continue;
            }
        }
        pos += 1;
    }
}

/// # Safety
///
/// The caller lends a live arena and a source buffer of at least `len`
/// bytes with a terminating NUL. A non-null `out_len` is writable.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_repair_source(
    arena: *mut Arena,
    source_ptr: *const c_char,
    len: c_int,
    out_len: *mut c_int,
) -> *mut c_char {
    if source_ptr.is_null() || len <= 0 {
        return ptr::null_mut();
    }
    // SAFETY: The caller supplies both the C string and its readable byte range.
    let (text, source) = unsafe {
        (
            CStr::from_ptr(source_ptr).to_bytes(),
            slice::from_raw_parts(source_ptr.cast::<u8>(), len as usize),
        )
    };
    if ![b"interface".as_slice(), b".() ->", b".()->"]
        .iter()
        .any(|needle| contains(text, needle))
    {
        return ptr::null_mut();
    }
    let mut insertions = Vec::new();
    collect_unit_insertions(source, &mut insertions);
    let cuts = collect_receiver_cuts(source);
    collect_delegation_insertions(source, &mut insertions);
    if insertions.is_empty() && cuts.is_empty() {
        return ptr::null_mut();
    }
    insertions.sort_by_key(|&(offset, _)| offset);
    let added: usize = insertions.iter().map(|&(_, bytes)| bytes.len()).sum();
    let removed: usize = cuts.iter().map(Range::len).sum();
    let capacity = source.len() + added - removed + 1;
    // SAFETY: The caller supplies the arena and the checked edit ranges fit
    // this allocation. Only the written prefix is returned to the caller.
    unsafe {
        let result = cbm_arena_alloc(arena, capacity).cast::<u8>();
        if result.is_null() {
            return ptr::null_mut();
        }
        let (mut pos, mut written) = (0, 0);
        let mut insertions = insertions.into_iter().peekable();
        let mut cuts = cuts.into_iter().peekable();
        while pos <= source.len() {
            while let Some((_, bytes)) =
                insertions.next_if(|&(offset, _)| offset == pos)
            {
                ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    result.add(written),
                    bytes.len(),
                );
                written += bytes.len();
            }
            if let Some(cut) = cuts.next_if(|cut| cut.start == pos) {
                pos = cut.end;
            } else {
                if let Some(&byte) = source.get(pos) {
                    result.add(written).write(byte);
                    written += 1;
                }
                pos += 1;
            }
        }
        result.add(written).write(0);
        cbm_ffi_mark_written(result.cast(), written + 1);
        if !out_len.is_null() {
            out_len.write(written as c_int);
            cbm_ffi_mark_written(out_len.cast(), size_of::<c_int>());
        }
        result.cast()
    }
}
