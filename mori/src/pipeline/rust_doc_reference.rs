//! Prepare one Rust intra-doc reference for lookup in the native index.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{mem::MaybeUninit, ptr, slice};

use super::rust_doc_lines::{Note, Scope, Span};
use super::rust_doc_path::{Entity, ITEM};

const MAX_SEGMENTS: usize = 16;
const SEGMENT_CAPACITY: usize = 96;
pub(crate) const FILE_LINK: u16 = 1;
const IMPL: u8 = 4;
const GRAPH_GAP: c_int = 5;
const UNPARSEABLE: c_int = 6;

type Name = *const c_char;

#[repr(C)]
pub(crate) struct DocLink {
    pub(super) source_qn: Name,
    pub(crate) raw: Name,
    pub(super) line: u32,
    pub(crate) def_line: u32,
    pub(super) syntax: u16,
    pub(crate) flags: u16,
}

#[repr(C)]
pub(super) struct ParsedPath {
    segments: [[c_char; SEGMENT_CAPACITY]; MAX_SEGMENTS],
    pub(super) count: c_int,
    pub(super) global: bool,
    disambiguator: c_int,
}

unsafe extern "C" {
    fn cbm_doclink_rs_parse_path(
        raw: Name,
        len: usize,
        lenient: bool,
        out: *mut ParsedPath,
    ) -> c_int;
}

impl ParsedPath {
    pub(super) fn parse(raw: &CStr) -> Option<Self> {
        let mut parsed = MaybeUninit::uninit();
        let status = unsafe {
            cbm_doclink_rs_parse_path(
                raw.as_ptr(),
                raw.to_bytes().len(),
                false,
                parsed.as_mut_ptr(),
            )
        };
        (status == 0).then(|| unsafe { parsed.assume_init() })
    }

    pub(super) fn names(&self) -> impl Iterator<Item = Name> + '_ {
        self.segments[..self.count as usize].iter().map(|segment| {
            if segment[0] == b'r' as c_char
                && segment[1] == b'#' as c_char
                && segment[2] != 0
            {
                segment[2..].as_ptr()
            } else {
                segment.as_ptr()
            }
        })
    }
}

#[repr(C)]
pub(super) struct Path {
    pub(super) segments: *const Name,
    pub(super) count: c_int,
    pub(super) global: bool,
}

#[repr(C)]
pub(super) struct Query<'a> {
    pub(super) index: *const c_void,
    pub(super) file: *const c_void,
    pub(super) link: &'a DocLink,
    pub(super) path: Path,
    pub(super) disambiguator: c_int,
    pub(super) module: c_int,
    pub(super) self_entity: Entity,
    pub(super) single: bool,
    pub(super) file_level: bool,
    pub(super) product: bool,
}

#[repr(C)]
pub(crate) struct FileLines {
    pub(super) file: *const c_void,
    pub(super) module: c_int,
    pub(super) err_line: u32,
    pub(super) spans: *const Span,
    pub(super) span_count: c_int,
    pub(super) scopes: *const Scope,
    pub(super) scope_count: c_int,
    pub(super) tests: *const u32,
    pub(super) test_count: c_int,
}

#[repr(C)]
pub(crate) struct Ops {
    pub(super) impl_self: unsafe extern "C" fn(*const c_void, c_int) -> Entity,
    pub(super) product:
        unsafe extern "C" fn(*const c_void, c_int, Entity) -> bool,
    pub(super) decide:
        unsafe extern "C" fn(&Query<'_>, *const c_void, *mut c_void),
}

// A zero-length arena range can point past the last record.
unsafe fn arena_range<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, count as usize) }
    }
}

unsafe fn notes_at(notes: &[Note], line: u32) -> impl Iterator<Item = &[u8]> {
    let first = notes.partition_point(|note| note.line < line);
    notes[first..]
        .iter()
        .take_while(move |note| note.line == line)
        .map(|note| unsafe { CStr::from_ptr(note.text) }.to_bytes())
}

/// The host supplies the sorted notes for the documented definition's file.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_is_local(
    notes: *const Note,
    count: c_int,
    line: u32,
    name: Name,
) -> bool {
    let notes = unsafe { arena_range(notes, count) };
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    unsafe { notes_at(notes, line) }.any(|names| {
        names.split_inclusive(|&byte| byte == b',').any(|part| {
            let candidate = part.strip_suffix(b",").unwrap_or(part);
            let plain = match candidate {
                [b'r', b'#', rest @ ..] if !rest.is_empty() => rest,
                _ => candidate,
            };
            plain == name
        })
    })
}

/// The host supplies the sorted notes and the qualified-name prefix for the file.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_is_unowned(
    notes: *const Note,
    count: c_int,
    line: u32,
    prefix: Name,
    qn: Name,
) -> bool {
    let notes = unsafe { arena_range(notes, count) };
    let prefix = unsafe { CStr::from_ptr(prefix) }.to_bytes();
    let qn = if qn.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(qn) }.to_bytes()
    };
    qn.strip_prefix(prefix).is_some_and(|suffix| {
        unsafe { notes_at(notes, line) }.any(|name| suffix == name)
    })
}

/// The host borrows the extracted link and the file's immutable index ranges.
/// The C decision callback receives a query valid only for the call. A
/// nonnegative result is the reason for an early unresolved outcome.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_resolve_reference(
    host: *const c_void,
    file: &FileLines,
    link: &DocLink,
    graph: *const c_void,
    ops: &Ops,
    out: *mut c_void,
) -> c_int {
    let raw = unsafe { CStr::from_ptr(link.raw) };
    let Some(parsed) = ParsedPath::parse(raw) else {
        return UNPARSEABLE;
    };
    let file_level = link.flags & FILE_LINK != 0;
    let line = link.def_line;
    if !file_level && file.err_line != 0 && line >= file.err_line {
        return GRAPH_GAP;
    }

    let count = parsed.count as usize;
    let mut segments = [ptr::null(); MAX_SEGMENTS];
    for (slot, name) in segments.iter_mut().zip(parsed.names()) {
        *slot = name;
    }
    let single = count == 1
        && !parsed.global
        && !matches!(
            unsafe { CStr::from_ptr(segments[0]) }.to_bytes(),
            b"crate" | b"self" | b"super" | b"Self"
        );

    let mut module = file.module;
    let mut self_entity = Entity::default();
    if !file_level {
        let spans = unsafe { arena_range(file.spans, file.span_count) };
        let i = spans.partition_point(|span| span.from <= line);
        if i > 0 {
            module = spans[i - 1].module;
        }
        let scopes = unsafe { arena_range(file.scopes, file.scope_count) };
        let i = scopes.partition_point(|scope| scope.start <= line);
        if i > 0 && scopes[i - 1].end >= line {
            let scope = &scopes[i - 1];
            if scope.item >= 0 {
                self_entity = Entity::new(ITEM, scope.item);
            } else {
                let entity = unsafe { (ops.impl_self)(host, scope.impl_id) };
                self_entity = if entity.kind == ITEM {
                    entity
                } else {
                    Entity::new(IMPL, scope.impl_id)
                };
            }
        }
    }
    let mut product = unsafe { (ops.product)(host, module, self_entity) };
    if product && !file_level {
        let tests = unsafe { arena_range(file.tests, file.test_count) };
        product = tests.binary_search(&line).is_err();
    }
    let query = Query {
        index: host,
        file: file.file,
        link,
        path: Path {
            segments: segments.as_ptr(),
            count: parsed.count,
            global: parsed.global,
        },
        disambiguator: parsed.disambiguator,
        module,
        self_entity,
        single,
        file_level,
        product,
    };
    unsafe { (ops.decide)(&query, graph, out) };
    -1
}
