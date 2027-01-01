//! The text of a source file, which is not always UTF-8.

use std::borrow::Cow;

/// What Windows-1252 has at 0x80 to 0x9F. It does not define five of them.
const C1: [char; 32] = [
    '€', '\u{fffd}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ',
    '\u{fffd}', 'Ž', '\u{fffd}', '\u{fffd}', '‘', '’', '“', '”', '•', '–', '—',
    '˜', '™', 'š', '›', 'œ', '\u{fffd}', 'ž', 'Ÿ',
];

/// The PDF reader also takes a file with other bytes before the header, such as
/// a byte order mark. `PDF_HEADER_WINDOW` in `pdf_internal.h` says how many.
pub(crate) fn is_pdf(bytes: &[u8]) -> bool {
    const HEADER: &[u8] = b"%PDF-";
    bytes[..bytes.len().min(1024 + HEADER.len())]
        .windows(HEADER.len())
        .any(|part| part == HEADER)
}

/// A picture or a program can have the extension of a source file. Some real
/// source has single zero bytes, so a binary file must also have many other
/// control characters. UTF-16 has zero bytes too, and is text. Zero bytes at the
/// end do not count, because some editors fill up a file with them. A script can
/// have an archive after its last line, but the header of a binary file has a
/// control character at once. The latest one seen is byte 21.
fn is_binary(bytes: &[u8]) -> bool {
    let end = bytes.iter().rposition(|&byte| byte != 0);
    let bytes = &bytes[..end.map_or(0, |last| last + 1)];
    let head = &bytes[..bytes.len().min(8000)];
    if !head.contains(&0)
        || head.starts_with(b"\xff\xfe")
        || head.starts_with(b"\xfe\xff")
        || is_pdf(bytes)
        || std::str::from_utf8(bytes).is_ok()
    {
        return false;
    }
    let is_control = |byte: &&u8| matches!(byte, 0..=8 | 14..=26 | 28..=31);
    head.iter().take(32).any(|byte| is_control(&byte))
        && head.iter().filter(is_control).count() * 20 >= head.len()
}

/// Valid UTF-8 stays as it is. In other text, each byte that is not part of
/// valid UTF-8 is read as Windows-1252. Lines keep their numbers, but what
/// follows such a byte moves, so a position counts only in the result.
pub(crate) fn source_text(bytes: &[u8]) -> Cow<'_, [u8]> {
    if std::str::from_utf8(bytes).is_ok() {
        return Cow::Borrowed(bytes);
    }
    let mut text = String::with_capacity(bytes.len() + bytes.len() / 8);
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|&byte| match byte {
            0x80..=0x9f => C1[usize::from(byte - 0x80)],
            _ => char::from(byte),
        }));
    }
    Cow::Owned(text.into_bytes())
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::*;
    use crate::ffi_output;
    use std::ffi::{c_char, c_int, c_void};
    use std::slice;

    unsafe extern "C" {
        fn cbm_alloc(class: c_int, size: usize) -> *mut c_void;
        fn cbm_free(class: c_int, block: *mut c_void);
    }

    /// The text of a file that C read, in a block of `class`, or of `malloc`
    /// if `class` is negative. It is `block` itself if that is valid UTF-8 or a
    /// PDF. A binary file gives `block` with no text. Otherwise `block` is
    /// released. `padding` zero bytes follow the text. NULL if memory runs out.
    ///
    /// # Safety
    /// A `block` that is not null has `*length` bytes, belongs to `class`, and
    /// goes over to this function. `padding` zero bytes follow it. `length` is
    /// valid for a write.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_source_text(
        class: c_int,
        block: *mut c_char,
        length: *mut usize,
        padding: usize,
    ) -> *mut c_char {
        if block.is_null() {
            return block;
        }
        // SAFETY: The caller supplies the block, its length and its class.
        unsafe {
            let bytes = slice::from_raw_parts(block.cast::<u8>(), *length);
            if is_pdf(bytes) {
                return block;
            }
            if is_binary(bytes) {
                block.write_bytes(0, *length);
                ffi_output::write(length, 0);
                return block;
            }
            let Cow::Owned(text) = source_text(bytes) else {
                return block;
            };
            let size = text.len() + padding;
            let copy = if class < 0 {
                libc::malloc(size)
            } else {
                cbm_alloc(class, size)
            }
            .cast::<u8>();
            if class < 0 {
                libc::free(block.cast());
            } else {
                cbm_free(class, block.cast());
            }
            if !copy.is_null() {
                copy.copy_from_nonoverlapping(text.as_ptr(), text.len());
                copy.add(text.len()).write_bytes(0, padding);
                ffi_output::written(copy, size);
                ffi_output::write(length, text.len());
            }
            copy.cast()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> String {
        String::from_utf8(source_text(bytes).into_owned()).unwrap()
    }

    #[test]
    fn valid_text_is_not_copied() {
        for text in [
            "",
            "plain",
            "größe 漢字 😀",
            "\u{feff}bom\r\n\0end",
            "\u{fffd}",
        ] {
            assert!(matches!(source_text(text.as_bytes()), Cow::Borrowed(same)
                if same == text.as_bytes()));
        }
    }

    #[test]
    fn other_bytes_are_windows_1252() {
        assert_eq!(read(b"Gr\xf6\xdfe"), "Größe");
        assert_eq!(read(b"\x93a\x94 \x96 5 \x80"), "“a” – 5 €");
        assert_eq!(read(b"\x81\x8d\x8f\x90\x9d"), "\u{fffd}".repeat(5));
        // All other bytes have a character of their own.
        let all: Vec<u8> = (0x80..=0xff).collect();
        let mut seen: Vec<char> = all
            .iter()
            .flat_map(|&b| read(&[b]).chars().collect::<Vec<_>>())
            .collect();
        assert_eq!(seen.len(), 128);
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 124);
    }

    #[test]
    fn a_pdf_may_have_other_bytes_before_its_header() {
        for before in [0, 1, 1024, 1025] {
            let file =
                [vec![b'\n'; before], b"%PDF-1.4\n\xe2".to_vec()].concat();
            assert_eq!(is_pdf(&file), before <= 1024, "{before}");
        }
        assert!(!is_pdf(b""));
        assert!(!is_pdf(b"%PDF"));
    }

    #[test]
    fn a_binary_file_is_no_text() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x02\x08\x06";
        assert!(is_binary(png));
        assert!(is_binary(b"bplist00\xd1\x01\x02Qa\x10\x01\x08\x0b\0\0\x01"));
        let mut pdf = b"%PDF-1.4\n".to_vec();
        pdf.extend(png);
        assert!(!is_binary(&pdf));
        // Valid UTF-8 and UTF-16 are text.
        assert!(!is_binary(b"a\0\x01\x02"));
        assert!(!is_binary(b"\xff\xfea\0b\0"));
        assert!(!is_binary(b"\xfe\xff\0a\0b"));
        // A C header of Doom 3 has a zero byte after each comment line.
        let line = b"/* Created:  9-MAR-2004 14 */\0\x82\r\n";
        assert!(!is_binary(&line.repeat(50)));
        assert!(!is_binary(b"Gr\xf6\xdfe"));
        // Zero bytes only fill up the end.
        for (lines, zeros) in [(1, 3), (1, 400), (1, 9000), (500, 9000)] {
            let text = b"int size(void); /* Gr\xf6\xdfe */\n".repeat(lines);
            let file = [text, vec![0; zeros]].concat();
            assert!(!is_binary(&file), "{lines} {zeros}");
        }
        assert!(!is_binary(b"int a; /* \xf6 */\r\n\x1a\0\0\0\0\0"));
        assert!(is_binary(&[&png[..], &[0; 400]].concat()));
        assert!(is_binary(b"SQLite format 3\0\x10\0\x01\x01\0\xff"));
        // An archive or a picture follows the script.
        let gzip = b"\x1f\x8b\x08\0\0\0\0\0\0\x03\xff";
        for script in [
            "#!/bin/sh\nunpack() { tail -n +4 \"$0\"; }\nunpack\nexit 0\n",
            "<?php function a() { return b(); }\n__halt_compiler();",
        ] {
            assert!(!is_binary(&[script.as_bytes(), gzip].concat()));
        }
        assert!(!is_binary(b""));
    }

    #[test]
    fn valid_parts_and_lines_stay() {
        assert_eq!(read("ö\n".repeat(2).as_bytes()), "ö\nö\n");
        assert_eq!(read(b"\xc3\xb6\n\xf6\r\n\xe6\xbc"), "ö\nö\r\næ¼");
        let binary: Vec<u8> = (0..=255).cycle().take(5000).collect();
        let lines = |b: &[u8]| b.iter().filter(|&&b| b == b'\n').count();
        assert_eq!(lines(&source_text(&binary)), lines(&binary));
    }
}
