//! Prepare a snippet from the byte buffer that supplied its freshness verdict.

use super::Window;
#[cfg(any(feature = "native-engine-abi", test))]
use crate::source_text::source_text;
#[cfg(feature = "native-engine-abi")]
use std::ffi::c_char;
#[cfg(any(feature = "native-engine-abi", test))]
use std::ffi::c_int;

pub(super) fn physical_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split_inclusive(|&byte| byte == b'\n')
}

fn captured_window<'a>(bytes: &'a [u8], window: &Window) -> Option<&'a [u8]> {
    let mut begin = 0;
    let mut end = 0;
    for (index, line) in
        physical_lines(bytes).take(window.end as usize).enumerate()
    {
        end += line.len();
        if index < (window.start - 1) as usize {
            begin = end;
        }
    }
    if begin == end {
        return None;
    }
    let source = &bytes[begin..end];
    // The C response has always treated the first NUL as the end of source.
    Some(source.split(|&byte| byte == 0).next().unwrap_or_default())
}

fn for_each_utf8_fragment(
    bytes: &[u8],
    normalize_crlf: bool,
    mut emit: impl FnMut(&[u8]),
) {
    for chunk in bytes.utf8_chunks() {
        let mut valid = chunk.valid().as_bytes();
        if normalize_crlf {
            while let Some(cr) =
                valid.windows(2).position(|pair| pair == b"\r\n")
            {
                emit(&valid[..cr]);
                valid = &valid[cr + 1..];
            }
        }
        emit(valid);
        // Preserve one replacement for each invalid byte, including every
        // byte of an incomplete multibyte sequence.
        for _ in chunk.invalid() {
            emit("\u{fffd}".as_bytes());
        }
    }
}

fn repair(bytes: &[u8], normalize_crlf: bool) -> Vec<u8> {
    let mut text = Vec::with_capacity(bytes.len());
    for_each_utf8_fragment(bytes, normalize_crlf, |part| {
        text.extend_from_slice(part);
    });
    text
}

/// The source of the window in a captured file. `None` when the file has no
/// such line.
#[cfg(any(feature = "native-engine-abi", test))]
pub(super) fn captured(window: &Window, file: &[u8]) -> Option<Vec<u8>> {
    captured_window(file, window)
        .map(|source| repair(&source_text(source), cfg!(windows)))
}

/// Repair UTF-8 in source that is already selected, such as PDF text.
#[cfg(any(feature = "native-engine-abi", test))]
pub(super) fn text(bytes: &[u8]) -> Vec<u8> {
    repair(bytes, false)
}

/// The length of the UTF-8 character at `text`, or 0 when it is invalid.
///
/// # Safety
/// `text` must be before `end` in one readable allocation.
#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_utf8_sequence_len(
    text: *const u8,
    end: *const u8,
) -> usize {
    // SAFETY: The caller supplies the readable range.
    let bytes = unsafe {
        let rest = end.offset_from(text) as usize;
        std::slice::from_raw_parts(text, rest.min(4))
    };
    bytes
        .utf8_chunks()
        .next()
        .and_then(|chunk| chunk.valid().chars().next())
        .map_or(0, char::len_utf8)
}

/// A copy of `text` with U+FFFD for each invalid byte. C releases it with
/// `free`. NULL when `text` is NULL or memory runs out.
///
/// # Safety
/// A non-null `text` must be a live terminated string.
#[cfg(feature = "native-engine-abi")]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_sanitize_utf8_lossy(
    text: *const c_char,
) -> *mut c_char {
    // SAFETY: The caller lends the string for this call.
    let Some(source) = (unsafe { crate::request::optional(text) }) else {
        return std::ptr::null_mut();
    };
    let clean = self::text(source.to_bytes());
    // SAFETY: The block holds the text and its terminator.
    unsafe {
        let copy = cbm_alloc(0, clean.len() + 1).cast::<u8>();
        if !copy.is_null() {
            copy.copy_from_nonoverlapping(clean.as_ptr(), clean.len());
            copy.add(clean.len()).write(0);
            crate::ffi_output::written(copy, clean.len() + 1);
        }
        copy.cast()
    }
}

#[cfg(feature = "native-engine-abi")]
unsafe extern "C" {
    fn cbm_alloc(class: c_int, size: usize) -> *mut std::ffi::c_void;
}

#[cfg(test)]
mod tests {
    use super::super::{WindowRequest, plan};
    use super::*;

    fn window(start: c_int, lines: c_int) -> Window {
        plan(&WindowRequest {
            node_start: 1,
            node_end: 4,
            requested_start: start,
            max_lines: lines,
            max_output_tokens: 128,
            explicit_full: true,
            explicit_outline: false,
            container: false,
        })
    }

    fn capture(window: &Window, bytes: &[u8]) -> Option<String> {
        captured(window, bytes).map(|text| String::from_utf8(text).unwrap())
    }

    #[test]
    fn captured_pages_keep_physical_lines_and_read_other_bytes_like_the_index() {
        let bytes = b"first\r\n\xe2\x82\r\n\xf0\x9f\x98\x80\nlast";
        let page = window(1, 2);
        assert!(page.clipped);
        let source = capture(&page, bytes).unwrap();
        let expected = if cfg!(windows) {
            "first\nâ‚\n"
        } else {
            "first\r\nâ‚\r\n"
        };
        assert_eq!(source, expected);
        assert_eq!(
            capture(&window(page.end + 1, 2), bytes).as_deref(),
            Some("😀\nlast"),
        );
    }

    #[test]
    fn empty_window_and_window_beginning_with_nul_are_distinct() {
        assert!(capture(&window(2, 1), b"one\n").is_none());
        assert!(capture(&window(1, 1), b"").is_none());
        assert_eq!(
            capture(&window(2, 1), b"one\n\0tail\n").as_deref(),
            Some(""),
        );
    }

    #[test]
    fn output_budget_prefixes_keep_complete_lines() {
        let safe = text(b"\xe2\x82\nlast");
        let mut lines = physical_lines(&safe);
        assert_eq!(lines.next(), Some("\u{fffd}\u{fffd}\n".as_bytes()));
        assert_eq!(lines.next(), Some(b"last".as_slice()));
        assert_eq!(lines.next(), None);
        assert_eq!(physical_lines(b"").count(), 0);
        assert_eq!(physical_lines(b"\n").count(), 1);
    }

    #[test]
    fn source_copy_normalizes_only_crlf_pairs_when_requested() {
        let bytes = b"one\r\n\xfftwo\r\nthree\r\xff\n";
        assert_eq!(
            repair(bytes, true),
            "one\n\u{fffd}two\nthree\r\u{fffd}\n".as_bytes()
        );
        assert_eq!(
            repair(bytes, false),
            "one\r\n\u{fffd}two\r\nthree\r\u{fffd}\n".as_bytes()
        );
    }

    #[cfg(feature = "native-engine-abi")]
    #[test]
    fn sequence_length_matches_the_utf8_table() {
        let length = |bytes: &[u8]| {
            let range = bytes.as_ptr_range();
            // SAFETY: Both pointers bound the same live slice.
            unsafe { cbm_mcp_utf8_sequence_len(range.start, range.end) }
        };
        for (bytes, expected) in [
            (b"a\xff".as_slice(), 1),
            (b"\0", 1),
            ("é".as_bytes(), 2),
            ("€x".as_bytes(), 3),
            ("😀".as_bytes(), 4),
            (b"\xc3", 0),
            (b"\xc0\x80", 0),
            (b"\xed\xa0\x80", 0),
            (b"\xf4\x90\x80\x80", 0),
            (b"\xf0\x9f\x98", 0),
        ] {
            assert_eq!(length(bytes), expected, "{bytes:?}");
        }
    }
}
