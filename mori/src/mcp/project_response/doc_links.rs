//! The doc-comment references in index_status: how many resolved, why the
//! others did not, and a sample of those.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use serde::Serialize;

use super::index_status::Pairs;
use crate::ffi_output::c_str;
use crate::request::{Store, optional};

const OK: c_int = 0;
// Match the preview limits in store.h.
const LONG_FIELD: usize = 1024;
const SHORT_FIELD: usize = 128;
const LOOKAHEAD: usize = 3;
/// CBM_DOCLINK_REASON_COUNT in doc_links.h.
const REASONS: c_int = 8;

/// `cbm_doc_link_reason_count_t`.
#[repr(C)]
struct ReasonCount {
    reason: *const c_char,
    count: c_int,
}

/// `cbm_doc_link_preview_text_t`: the start of a stored text, which can hold
/// any byte.
#[repr(C)]
struct PreviewText {
    text: *const c_char,
    length: usize,
    original_bytes: u64,
}

/// `cbm_doc_link_preview_row_t`.
#[repr(C)]
struct PreviewRow {
    path: PreviewText,
    line: c_int,
    syntax: PreviewText,
    raw: PreviewText,
    reason: PreviewText,
}

#[derive(Debug, PartialEq)]
struct Preview {
    text: String,
    included: usize,
    truncated: bool,
    escaped: bool,
}

/// Characters that a reader could not see or that reorder the text around.
fn hidden(scalar: char) -> bool {
    matches!(scalar,
        '\0'..='\x1f' | '\x7f' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        | '\u{e0000}'..='\u{e007f}')
}

/// The first character, or `None` when the bytes do not start with one.
fn first_char(bytes: &[u8]) -> Option<char> {
    let head = &bytes[..bytes.len().min(4)];
    let valid = match str::from_utf8(head) {
        Ok(text) => text,
        Err(error) => str::from_utf8(&head[..error.valid_up_to()]).ok()?,
    };
    valid.chars().next()
}

/// Show as much of `source` as fits `budget` output bytes, in whole
/// characters. Hidden characters and invalid bytes show as escapes.
fn preview(source: &[u8], original_bytes: u64, budget: usize) -> Preview {
    let reserved =
        source.starts_with(b"@bytes:") || source.starts_with(b"@utf8:");
    let mut out = Preview {
        text: String::new(),
        included: 0,
        truncated: false,
        escaped: false,
    };
    while out.included < source.len() && out.text.len() < budget {
        let rest = &source[out.included..];
        let (token, consumed, escaped) = match first_char(rest) {
            None => (format!("\\x{:02X}", rest[0]), 1, true),
            Some('\\') => ("\\\\".to_owned(), 1, true),
            Some(scalar)
                if hidden(scalar) || (out.included == 0 && reserved) =>
            {
                let code = u32::from(scalar);
                (format!("\\u{{{code:04X}}}"), scalar.len_utf8(), true)
            }
            Some(scalar) => (scalar.to_string(), scalar.len_utf8(), false),
        };
        if token.len() > budget - out.text.len() {
            break;
        }
        out.text.push_str(&token);
        out.included += consumed;
        out.escaped |= escaped;
    }
    out.truncated = (out.included as u64) < original_bytes;
    out
}

#[derive(Serialize)]
struct Sample {
    rel_path: String,
    line: c_int,
    syntax: String,
    raw: String,
    reason: String,
}

#[derive(Serialize)]
struct Shortened {
    sample_index: usize,
    field: &'static str,
    original_bytes: u64,
    included_source_bytes: usize,
    truncated: bool,
    escaped: bool,
}

#[derive(Serialize)]
pub(super) struct DocLinks {
    mentions: c_int,
    unresolved: Pairs<String, i64>,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    samples: Option<Vec<Sample>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    samples_preview: Option<Vec<Shortened>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    samples_preview_note: Option<&'static str>,
}

/// Row counts by reason, whether the table exists, and whether it could be
/// read.
fn reasons(
    store: &Store<'_>,
    project: &CStr,
) -> (Vec<(String, i64)>, bool, bool) {
    let mut rows: *mut ReasonCount = ptr::null_mut();
    let mut count = 0;
    let mut samples = ptr::null_mut();
    let mut sample_count = 0;
    let mut present = false;
    // SAFETY: The store is live. C allocates both lists, which are released
    // after the reasons are copied.
    unsafe {
        let status = cbm_store_doc_links_summary(
            store.as_ptr(),
            c_str(project),
            &mut rows,
            &mut count,
            &mut samples,
            &mut sample_count,
            0,
            &mut present,
        );
        let copy = view(rows, count)
            .iter()
            .map(|row| {
                let reason = optional(row.reason).unwrap_or(c"");
                (reason.to_string_lossy().into_owned(), row.count.into())
            })
            .collect();
        cbm_store_free_doc_link_reasons(rows, count);
        cbm_store_free_doc_links(samples, sample_count);
        (copy, present, status == OK)
    }
}

/// # Safety
/// `data` holds `count` initialized rows that live for `'a`, unless `count`
/// is 0.
unsafe fn view<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    match usize::try_from(count) {
        // SAFETY: The caller supplies the live rows.
        Ok(count) if count > 0 => unsafe { slice::from_raw_parts(data, count) },
        _ => &[],
    }
}

type Samples = (Vec<Sample>, Vec<Shortened>);

/// `None` when the rows could not be read or prepared.
fn samples(
    store: &Store<'_>,
    project: &CStr,
    table_present: bool,
) -> Option<Samples> {
    let mut rows: *mut PreviewRow = ptr::null_mut();
    let mut count = 0;
    let mut present = false;
    // SAFETY: The store is live. C allocates the rows, which are released
    // after the previews are made.
    unsafe {
        let status = cbm_store_doc_links_preview(
            store.as_ptr(),
            c_str(project),
            &mut rows,
            &mut count,
            &mut present,
        );
        let samples = (status == OK && present == table_present)
            .then(|| previews(view(rows, count)))
            .flatten();
        cbm_store_free_doc_link_previews(rows, count);
        samples
    }
}

/// # Safety
/// The rows own their texts.
unsafe fn previews(rows: &[PreviewRow]) -> Option<Samples> {
    let mut samples = Vec::new();
    let mut shortened = Vec::new();
    // A row without a path marks a failure of the whole layer.
    for row in rows.iter().filter(|row| row.path.original_bytes != 0) {
        let sample_index = samples.len();
        let mut show = |field, source: &PreviewText, budget| {
            if source.text.is_null()
                || source.length > budget + LOOKAHEAD
                || source.original_bytes < source.length as u64
                || fail_copy()
            {
                return None;
            }
            // SAFETY: The row owns this many bytes.
            let bytes = unsafe {
                slice::from_raw_parts(source.text.cast(), source.length)
            };
            let preview = preview(bytes, source.original_bytes, budget);
            if preview.truncated || preview.escaped {
                shortened.push(Shortened {
                    sample_index,
                    field,
                    original_bytes: source.original_bytes,
                    included_source_bytes: preview.included,
                    truncated: preview.truncated,
                    escaped: preview.escaped,
                });
            }
            Some(preview.text)
        };
        samples.push(Sample {
            rel_path: show("rel_path", &row.path, LONG_FIELD)?,
            line: row.line,
            syntax: show("syntax", &row.syntax, SHORT_FIELD)?,
            raw: show("raw", &row.raw, LONG_FIELD)?,
            reason: show("reason", &row.reason, SHORT_FIELD)?,
        });
    }
    Some((samples, shortened))
}

/// Whether the doc-link layer writes this reason. Any other text in the table
/// came from elsewhere, and never becomes a key of the reply.
fn known(reason: &str) -> bool {
    (0..REASONS).any(|index| {
        // SAFETY: C returns a static string for every index.
        let name = unsafe { CStr::from_ptr(cbm_doclink_reason_name(index)) };
        name.to_bytes() == reason.as_bytes()
    })
}

pub(super) fn read(
    store: &Store<'_>,
    project: &CStr,
    with_samples: bool,
) -> DocLinks {
    // SAFETY: The store is live.
    let mentions = unsafe {
        cbm_store_count_edges_by_type(
            store.as_ptr(),
            c_str(project),
            c_str(c"MENTIONS"),
        )
    };
    let (rows, present, readable) = reasons(store, project);
    let samples = (with_samples && readable)
        .then(|| samples(store, project, present))
        .flatten();
    let sample_failed = with_samples && samples.is_none();

    let mut error = !readable || mentions < 0 || !present || sample_failed;
    let mut unresolved = Vec::new();
    let mut unrecognized = 0;
    for (reason, count) in rows {
        if reason == "error" {
            // The layer records its own failure in such a row.
            error = true;
        } else if known(&reason) {
            unresolved.push((reason, count));
        } else {
            error = true;
            unrecognized += count;
        }
    }
    if unrecognized > 0 {
        unresolved.push(("unrecognized_reason".to_owned(), unrecognized));
    }
    if !readable || sample_failed {
        crate::request::project::warn(
            c"index_status.doc_links",
            [(c"project", project), (c"reason", c"read_failed")],
        );
    }
    let hint = if !error {
        None
    } else if sample_failed && readable {
        Some("Doc-link samples could not be prepared; retry index_status.")
    } else if !present && readable {
        Some(
            "This index predates doc-comment links; re-run index_repository(repo_path=...).",
        )
    } else {
        Some(
            "The doc-link layer failed or its table could not be read; re-run index_repository(repo_path=...).",
        )
    };
    let (samples, shortened) = samples.unzip();
    let shortened = shortened.filter(|list| !list.is_empty());
    DocLinks {
        mentions: mentions.max(0),
        unresolved: Pairs(unresolved),
        status: if error { "error" } else { "ok" },
        hint,
        samples,
        samples_preview_note: shortened.is_some().then_some(
            "Sample text is shown as previews; complete values remain in doc_link_unresolved.",
        ),
        samples_preview: shortened,
    }
}

#[cfg(not(feature = "native-engine-test-seams"))]
fn fail_copy() -> bool {
    false
}

#[cfg(feature = "native-engine-test-seams")]
use seam::fail_copy;

/// Lets a C test fail the copy of one sample text.
#[cfg(feature = "native-engine-test-seams")]
mod seam {
    use std::ffi::c_int;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};

    static COUNTDOWN: AtomicI32 = AtomicI32::new(-1);
    static FAILED: AtomicBool = AtomicBool::new(false);

    pub(super) fn fail_copy() -> bool {
        let fail = COUNTDOWN.fetch_update(Relaxed, Relaxed, |left| {
            (left >= 0).then(|| left - 1)
        }) == Ok(0);
        if fail {
            FAILED.store(true, Relaxed);
        }
        fail
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_mcp_doc_links_test_fail_sample_alloc_after(copies: c_int) {
        FAILED.store(false, Relaxed);
        COUNTDOWN.store(copies.max(-1), Relaxed);
    }

    #[unsafe(no_mangle)]
    extern "C" fn cbm_mcp_doc_links_test_sample_alloc_failed() -> bool {
        FAILED.load(Relaxed)
    }
}

// Keep in sync with the assertions in mcp_project_tools.c.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ReasonCount>() == 16);
    assert!(size_of::<PreviewRow>() == 104);
};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_doclink_reason_name(reason: c_int) -> *const c_char;
    fn cbm_store_count_edges_by_type(
        store: *mut c_void,
        project: *const c_char,
        edge_type: *const c_char,
    ) -> c_int;
    fn cbm_store_doc_links_summary(
        store: *mut c_void,
        project: *const c_char,
        reasons: *mut *mut ReasonCount,
        reason_count: *mut c_int,
        samples: *mut *mut c_void,
        sample_count: *mut c_int,
        sample_limit: c_int,
        present: *mut bool,
    ) -> c_int;
    fn cbm_store_doc_links_preview(
        store: *mut c_void,
        project: *const c_char,
        rows: *mut *mut PreviewRow,
        count: *mut c_int,
        present: *mut bool,
    ) -> c_int;
    fn cbm_store_free_doc_link_reasons(rows: *mut ReasonCount, count: c_int);
    fn cbm_store_free_doc_links(rows: *mut c_void, count: c_int);
    fn cbm_store_free_doc_link_previews(rows: *mut PreviewRow, count: c_int);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(source: &[u8], budget: usize) -> (String, usize, bool, bool) {
        let shown = preview(source, source.len() as u64, budget);
        (shown.text, shown.included, shown.truncated, shown.escaped)
    }

    #[test]
    fn previews_escape_what_a_reader_cannot_see() {
        let all = |text: &str, length, escaped| {
            (text.to_owned(), length, false, escaped)
        };
        assert_eq!(shown("größe".as_bytes(), 32), all("größe", 7, false));
        assert_eq!(shown(b"a\\b", 32), all("a\\\\b", 3, true));
        assert_eq!(shown(b"\x01\xff", 32), all("\\u{0001}\\xFF", 2, true));
        // An incomplete character shows byte by byte.
        assert_eq!(shown(b"\xe2\x82", 32), all("\\xE2\\x82", 2, true));
        assert_eq!(shown(b"@utf8:x", 32), all("\\u{0040}utf8:x", 7, true));
    }

    #[test]
    fn previews_end_at_a_whole_character_or_escape() {
        assert_eq!(shown("aé".as_bytes(), 2), ("a".to_owned(), 1, true, false));
        assert_eq!(shown(b"ab\xff", 5), ("ab".to_owned(), 2, true, false));
        assert_eq!(shown(b"abc", 3), ("abc".to_owned(), 3, false, false));
    }
}
