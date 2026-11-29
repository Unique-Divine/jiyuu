//! JSDoc parameter and return tags used by the JavaScript resolver.

use std::ffi::{c_char, c_void};
use std::ptr::null;
use std::slice;

type EmitTag = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    usize,
    *const c_char,
    usize,
);

fn skip_horizontal_space(text: &[u8]) -> &[u8] {
    let count = text
        .iter()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    &text[count..]
}

fn scan_tags(mut text: &[u8], mut emit: impl FnMut(&[u8], Option<&[u8]>)) {
    while let Some(at) = text.iter().position(|&b| b == b'@') {
        text = &text[at + 1..];
        let tag_len = text.iter().take_while(|b| b.is_ascii_lowercase()).count();
        let (tag, after_tag) = text.split_at(tag_len);
        text = after_tag;
        if !matches!(tag, b"param" | b"return" | b"returns") {
            continue;
        }

        text = skip_horizontal_space(text);
        let Some(body) = text.strip_prefix(b"{") else {
            continue;
        };
        let mut depth = 1;
        let Some(close) = body.iter().position(|&b| {
            match b {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let ty = &body[..close];
        text = &body[close + 1..];

        if tag == b"param" {
            text = skip_horizontal_space(text);
            let name_len = text
                .iter()
                .take_while(|&&b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.')
                })
                .count();
            let (name, remaining) = text.split_at(name_len);
            text = remaining;
            // The resolver parses the type even when the parameter name is empty.
            emit(ty, Some(name));
        } else {
            emit(ty, None);
        }
    }
}

/// # Safety
/// Non-null `text` must point to `len` readable bytes for this call. The
/// callback borrows both byte slices only until it returns. A null name
/// denotes a return tag.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_scan_jsdoc(
    text: *const c_char,
    len: usize,
    context: *mut c_void,
    emit: EmitTag,
) {
    if text.is_null() || len == 0 {
        return;
    }
    // SAFETY: The caller lends the comment text for the duration of the scan.
    let text = unsafe { slice::from_raw_parts(text.cast::<u8>(), len) };
    scan_tags(text, |ty, name| {
        let (name, name_len) =
            name.map_or((null(), 0), |name| (name.as_ptr().cast(), name.len()));
        // SAFETY: The slices borrow the live comment and the caller lends the
        // output context to the callback for this scan.
        unsafe { emit(context, ty.as_ptr().cast(), ty.len(), name, name_len) };
    });
}
