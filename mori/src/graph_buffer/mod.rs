mod keys;
mod props;
use crate::native_graph_buffer::Node;
use props::Span;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
const STRING: i32 = 3;
unsafe extern "C" {
    fn cbm_alloc(class: i32, size: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
}

// SAFETY contract for these private adapters: the C buffer owns each input
// string through the call, and may represent an absent property with NULL.
unsafe fn text<'a>(p: *const c_char) -> Option<&'a CStr> {
    if p.is_null() {
        return None;
    }
    // SAFETY: callers pass a live NUL-terminated input.
    Some(unsafe { CStr::from_ptr(p) })
}
unsafe fn bytes<'a>(p: *const c_char) -> &'a [u8] {
    // SAFETY: same contract as text.
    unsafe { text(p) }.map_or(&[], CStr::to_bytes)
}
fn owned(value: Option<String>) -> *mut c_char {
    let Some(s) = value else {
        return ptr::null_mut();
    };
    // SAFETY: allocate room for the complete payload and trailing NUL.
    unsafe {
        let p = cbm_alloc(STRING, s.len() + 1).cast::<u8>();
        if !p.is_null() {
            ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
            *p.add(s.len()) = 0;
        }
        p.cast()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_edge_key(
    out: *mut u8,
    size: usize,
    src: i64,
    tgt: i64,
    kind: *const c_char,
    props: *const c_char,
) {
    // SAFETY: C provides a writable key buffer and borrowed strings.
    unsafe {
        keys::key(
            std::slice::from_raw_parts_mut(out, size),
            src,
            Some(tgt),
            bytes(kind),
            bytes(props),
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_index_key(
    out: *mut u8,
    size: usize,
    src: i64,
    kind: *const c_char,
) {
    // SAFETY: C provides a writable key buffer and borrowed kind.
    unsafe {
        keys::key(
            std::slice::from_raw_parts_mut(out, size),
            src,
            None,
            bytes(kind),
            &[],
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_hash(
    key: *const c_char,
    a: *mut u64,
    b: *mut u64,
) {
    // SAFETY: C passes the terminated key and two writable words.
    unsafe { (*a, *b) = keys::hash(bytes(key)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_definition(label: *const c_char) -> bool {
    // SAFETY: the definition owns its label for this call.
    props::definition(unsafe { bytes(label) })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_rank(
    label: *const c_char,
    p: *const c_char,
) -> i32 {
    // SAFETY: both fields belong to the compared definition.
    unsafe { props::rank(bytes(label), bytes(p)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_confidence(p: *const c_char) -> f64 {
    // SAFETY: the caller holds the property string.
    unsafe { text(p) }.map_or(-1.0, props::confidence)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_replace(
    old: *const c_char,
    new: *const c_char,
) -> bool {
    // SAFETY: neither property string changes until the comparison returns.
    unsafe { props::replace(text(old), text(new)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_swift(
    a: *const c_char,
    b: *const c_char,
) -> *mut c_char {
    // SAFETY: the node and arrival retain their properties until return.
    owned(unsafe { props::swift(bytes(a), bytes(b)) })
}

#[repr(C)]
struct RawSpan {
    file: *const c_char,
    start: i32,
    end: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_gbuf_variants(
    node: *mut Node,
    items: *const RawSpan,
    count: usize,
) {
    // SAFETY: settlement owns the live node and borrows its initialized spans.
    unsafe {
        let n = &mut *node;
        let mut spans = Vec::with_capacity(count);
        for i in 0..count {
            let s = &*items.add(i);
            let Ok(file_path) = std::str::from_utf8(bytes(s.file)) else {
                return;
            };
            spans.push(Span {
                file_path,
                start_line: s.start,
                end_line: s.end,
            });
        }
        let own = if n.start_line > 0 && props::definition(bytes(n.label)) {
            let Ok(file_path) = std::str::from_utf8(bytes(n.file_path)) else {
                return;
            };
            Some(Span {
                file_path,
                start_line: n.start_line,
                end_line: n.end_line,
            })
        } else {
            None
        };
        let out =
            owned(props::variants(bytes(n.properties_json), own, &mut spans));
        if !out.is_null() {
            cbm_free(STRING, n.properties_json.cast_mut().cast());
            n.properties_json = out;
        }
    }
}
