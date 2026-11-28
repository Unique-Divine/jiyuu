//! Import rows borrowed by the C sink as it copies them into the result arena.

use std::ffi::{c_char, c_int, c_void};

use crate::native_tree::BorrowedNode;

#[repr(C)]
struct Bytes {
    data: *const c_char,
    len: usize,
}

impl From<Option<&[u8]>> for Bytes {
    fn from(text: Option<&[u8]>) -> Self {
        match text {
            Some(text) => Self {
                data: text.as_ptr().cast(),
                len: text.len(),
            },
            None => Self {
                data: std::ptr::null(),
                len: 0,
            },
        }
    }
}

#[repr(C)]
pub(crate) struct ImportRow {
    local: Bytes,
    path: Bytes,
    member: Bytes,
    is_default: bool,
    local_name_synthesized: bool,
    kind: c_int,
}

pub(crate) type Emit = unsafe extern "C" fn(*mut c_void, *const ImportRow);

// Values match CBMImportKind.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum ImportKind {
    Module = 0,
    Function = 1,
    Const = 2,
}

pub(crate) struct Import<'source> {
    pub(crate) path: &'source [u8],
    pub(crate) local: Option<&'source [u8]>,
    pub(crate) member: Option<&'source [u8]>,
    pub(crate) is_default: bool,
    pub(crate) local_name_synthesized: bool,
    pub(crate) kind: ImportKind,
}

impl<'source> Import<'source> {
    pub(crate) fn module(path: &'source [u8]) -> Self {
        Self {
            path,
            local: Some(path_last(c_string_bytes(path))),
            member: None,
            is_default: false,
            local_name_synthesized: false,
            kind: ImportKind::Module,
        }
    }

    /// The callback may read the row and its strings only during the call.
    pub(crate) unsafe fn emit(self, context: *mut c_void, emit: Emit) {
        let row = ImportRow {
            local: self.local.into(),
            path: Some(self.path).into(),
            member: self.member.into(),
            is_default: self.is_default,
            local_name_synthesized: self.local_name_synthesized,
            kind: self.kind as c_int,
        };
        // SAFETY: The caller supplies a live context and a synchronous sink.
        unsafe { emit(context, &row) };
    }
}

pub(crate) fn path_last(path: &[u8]) -> &[u8] {
    path.rsplit(|byte| matches!(byte, b'/' | b'.' | b':' | b'\\'))
        .next()
        .unwrap_or(path)
}

pub(crate) fn c_string_bytes(text: &[u8]) -> &[u8] {
    text.split(|byte| *byte == 0).next().unwrap_or(text)
}

pub(crate) fn strip_quotes(path: &[u8]) -> &[u8] {
    let path = c_string_bytes(path);
    match path {
        [b'\'', inner @ .., b'\''] | [b'"', inner @ .., b'"'] => inner,
        _ => path,
    }
}

pub(crate) fn generic_path<'source>(
    node: BorrowedNode<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    let field = [c"path", c"source", c"module", c"name"]
        .into_iter()
        .find_map(|field| node.field(field));
    let path = if let Some(field) = field {
        field.text(source)?
    } else {
        let mut text = c_string_bytes(node.text(source)?);
        if let Some(space) = text.iter().position(|byte| *byte == b' ') {
            text = &text[space + 1..];
        }
        text.strip_suffix(b";").unwrap_or(text)
    };
    let path = strip_quotes(path);
    (!path.is_empty()).then_some(path)
}
