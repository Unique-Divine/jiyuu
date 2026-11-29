//! Fold Python and JS/TS URL expressions against the file's string constants.

use std::borrow::Cow;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::lang_specs::lang;
use crate::native_tree::{BorrowedNode, RawNode};

const FOLD_BUF: usize = 512;
const MAX_DEPTH: usize = 16;
const MAX_OBJECT_DEPTH: usize = 4;
const NAME_BUF: usize = 256;
const MAX_CONSTANTS: usize = 256;
const UNKNOWN: &[u8] = b"{}";

type Folded<'a> = Cow<'a, [u8]>;

unsafe extern "C" {
    fn cbm_arena_strndup(
        arena: *mut c_void,
        bytes: *const c_char,
        len: usize,
    ) -> *const c_char;
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn isalnum(byte: c_int) -> c_int;
}

#[repr(C)]
struct StringConstants {
    names: [*const c_char; MAX_CONSTANTS],
    values: [*const c_char; MAX_CONSTANTS],
    url_values: [*const c_char; MAX_CONSTANTS],
    is_url_builder: [bool; MAX_CONSTANTS],
    count: c_int,
}

impl StringConstants {
    fn lookup(&self, name: &[u8], url: bool) -> Option<&[u8]> {
        for i in 0..self.count as usize {
            if self.is_url_builder[i] || self.values[i].is_null() {
                continue;
            }
            // SAFETY: The C map holds arena-owned C strings for its active entries.
            if unsafe { CStr::from_ptr(self.names[i]).to_bytes() } == name {
                let value = if url && !self.url_values[i].is_null() {
                    self.url_values[i]
                } else {
                    self.values[i]
                };
                return Some(unsafe { CStr::from_ptr(value).to_bytes() });
            }
        }
        None
    }

    fn push(
        &mut self,
        name: *const c_char,
        value: *const c_char,
        url: *const c_char,
    ) {
        let i = self.count as usize;
        if i >= MAX_CONSTANTS || name.is_null() || value.is_null() {
            return;
        }
        self.names[i] = name;
        self.values[i] = value;
        self.url_values[i] = url;
        self.is_url_builder[i] = false;
        self.count += 1;
    }
}

// The C caller owns the arena for the entire fold and any stored results.
#[derive(Clone, Copy)]
struct Arena(*mut c_void);

impl Arena {
    fn copy(self, bytes: &[u8]) -> *const c_char {
        let data = if bytes.is_empty() {
            c"".as_ptr()
        } else {
            bytes.as_ptr().cast()
        };
        // SAFETY: The caller supplies a live arena. Mark Rust's initialized bytes
        // before C copies them, so MSan can track the copy.
        unsafe {
            cbm_ffi_mark_written(data.cast(), bytes.len());
            cbm_arena_strndup(self.0, data, bytes.len())
        }
    }

    fn store(self, value: Option<Folded<'_>>) -> *const c_char {
        match value {
            None => ptr::null(),
            // Borrowed folds are slices of an arena-owned NUL-terminated constant.
            Some(Cow::Borrowed(bytes)) => bytes.as_ptr().cast(),
            Some(Cow::Owned(bytes)) => self.copy(&bytes),
        }
    }
}

fn c_string_bytes(text: &[u8]) -> &[u8] {
    text.split(|&byte| byte == 0).next().unwrap_or_default()
}

fn literal_text(mut text: &[u8]) -> bool {
    while let Some(rest) = text.strip_prefix(UNKNOWN) {
        text = rest;
    }
    !text.is_empty()
}

fn literal_path(mut text: &[u8]) -> bool {
    while !text.is_empty() {
        if let Some(rest) = text
            .strip_prefix(UNKNOWN)
            .or_else(|| text.strip_prefix(b"/"))
        {
            text = rest;
        } else {
            return true;
        }
    }
    false
}

fn relative_path(text: &[u8]) -> bool {
    // SAFETY: isalnum accepts every unsigned byte promoted to c_int.
    let alnum = |byte: u8| unsafe { isalnum(c_int::from(byte)) != 0 };
    if !text
        .first()
        .is_some_and(|&byte| alnum(byte) || byte == b'_')
    {
        return false;
    }
    let mut slash = false;
    let mut segment_after_slash = false;
    for (i, &byte) in text.iter().enumerate() {
        if byte == b'/' {
            if text.get(i + 1) == Some(&b'/') {
                return false;
            }
            slash = true;
        } else {
            if !alnum(byte) && !b"-_.~%{}".contains(&byte) {
                return false;
            }
            segment_after_slash |= slash;
        }
    }
    segment_after_slash
}

fn rooted(text: &[u8]) -> Vec<u8> {
    [b"/", text].concat()
}

#[derive(Default)]
struct FoldBuffer {
    bytes: Vec<u8>,
    overflow: bool,
    url: bool,
    base_ref: bool,
    has_parts: bool,
}

impl FoldBuffer {
    fn new(url: bool) -> Self {
        Self {
            url,
            ..Self::default()
        }
    }

    fn append(&mut self, mut part: &[u8]) {
        if self.url
            && self.bytes.ends_with(b"/")
            && !self.bytes.ends_with(b":/")
            && let Some(tail) = part.strip_prefix(b"/")
        {
            part = tail;
        }
        if self.bytes.len() + part.len() >= FOLD_BUF {
            self.overflow = true;
        } else {
            self.bytes.extend_from_slice(part);
        }
    }

    fn finish(self) -> Option<Vec<u8>> {
        if self.overflow {
            return None;
        }
        if self.url && self.base_ref && relative_path(&self.bytes) {
            return Some(rooted(&self.bytes));
        }
        Some(self.bytes)
    }
}

fn transparent(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"parenthesized_expression"
            | b"as_expression"
            | b"satisfies_expression"
            | b"non_null_expression"
    )
}

fn foldable(node: BorrowedNode<'_>) -> bool {
    let kind = node.kind().to_bytes();
    match kind {
        b"string" => {
            node.named_children()
                .any(|child| child.kind() == c"interpolation")
                || node.indexed_children().next().is_some_and(|start| {
                    start.kind() == c"string_start" && start.range().len() > 1
                })
        }
        b"template_string"
        | b"binary_expression"
        | b"binary_operator"
        | b"identifier"
        | b"member_expression"
        | b"concatenated_string" => true,
        _ => transparent(kind),
    }
}

struct Folder<'source, 'map> {
    source: &'source [u8],
    constants: &'map StringConstants,
}

impl<'source, 'map> Folder<'source, 'map> {
    fn text(&self, node: BorrowedNode<'_>) -> Option<&'source [u8]> {
        node.text(self.source).map(c_string_bytes)
    }

    fn append_part(
        &self,
        buffer: &mut FoldBuffer,
        part: BorrowedNode<'_>,
        depth: usize,
    ) {
        let kind = part.kind().to_bytes();
        let expression = match kind {
            b"template_substitution" => part.named_children().next(),
            b"interpolation" => part.field(c"expression"),
            _ => Some(part),
        };
        let value =
            expression.and_then(|expr| self.fold(expr, depth + 1, buffer.url));
        let bytes = value.as_deref().unwrap_or(UNKNOWN);
        if !buffer.has_parts {
            buffer.base_ref = matches!(
                kind,
                b"identifier"
                    | b"member_expression"
                    | b"template_substitution"
                    | b"interpolation"
            ) && !bytes.starts_with(UNKNOWN);
        }
        buffer.has_parts = true;
        buffer.append(bytes);
    }

    fn string(
        &self,
        node: BorrowedNode<'_>,
        depth: usize,
        url: bool,
    ) -> Option<Vec<u8>> {
        let mut buffer = FoldBuffer::new(url);
        for child in node.named_children() {
            let literal = match child.kind().to_bytes() {
                b"template_substitution" | b"interpolation" => {
                    self.append_part(&mut buffer, child, depth);
                    continue;
                }
                b"string_fragment" | b"string_content" | b"escape_sequence" => {
                    self.text(child).unwrap_or_default()
                }
                b"escape_interpolation" => b"{",
                _ => continue,
            };
            buffer.has_parts = true;
            buffer.append(literal);
        }
        buffer.finish()
    }

    fn dotted_name(
        &self,
        node: BorrowedNode<'_>,
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Option<()> {
        let leaf = match node.kind().to_bytes() {
            b"identifier" => self.text(node)?,
            b"member_expression" if depth < MAX_OBJECT_DEPTH => {
                let object = node.field(c"object")?;
                let property = node
                    .field(c"property")
                    .filter(|n| n.kind() == c"property_identifier")?;
                self.dotted_name(object, out, depth + 1)?;
                out.push(b'.');
                self.text(property)?
            }
            _ => return None,
        };
        if out.len() + leaf.len() >= NAME_BUF {
            return None;
        }
        out.extend_from_slice(leaf);
        Some(())
    }

    fn fold(
        &self,
        node: BorrowedNode<'_>,
        depth: usize,
        url: bool,
    ) -> Option<Folded<'map>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let kind = node.kind().to_bytes();
        match kind {
            b"string" | b"template_string" => {
                self.string(node, depth, url).map(Cow::Owned)
            }
            b"identifier" | b"member_expression" => {
                let mut name = Vec::new();
                self.dotted_name(node, &mut name, 0)?;
                self.constants.lookup(&name, url).map(Cow::Borrowed)
            }
            b"binary_expression"
            | b"binary_operator"
            | b"concatenated_string" => {
                let mut buffer = FoldBuffer::new(url);
                if kind == b"concatenated_string" {
                    for child in node.named_children() {
                        self.append_part(&mut buffer, child, depth);
                    }
                } else {
                    if self.text(node.field(c"operator")?)? != b"+" {
                        return None;
                    }
                    self.append_part(&mut buffer, node.field(c"left")?, depth);
                    self.append_part(&mut buffer, node.field(c"right")?, depth);
                }
                buffer.finish().map(Cow::Owned)
            }
            _ if transparent(kind) => {
                self.fold(node.named_children().next()?, depth + 1, url)
            }
            _ => None,
        }
    }
}

fn unwrap_value<'tree>(
    mut node: BorrowedNode<'tree>,
    source: &[u8],
) -> BorrowedNode<'tree> {
    for _ in 0..MAX_OBJECT_DEPTH {
        let kind = node.kind().to_bytes();
        if transparent(kind)
            && let Some(child) = node.named_children().next()
        {
            node = child;
            continue;
        }
        if kind != b"call_expression"
            || node
                .field(c"function")
                .and_then(|f| f.text(source))
                .map(c_string_bytes)
                != Some(b"Object.freeze")
        {
            break;
        }
        let Some(args) = node
            .field(c"arguments")
            .filter(|args| args.named_child_count() == 1)
        else {
            break;
        };
        let Some(arg) = args.named_children().next() else {
            break;
        };
        node = arg;
    }
    node
}

fn record_value(
    constants: &mut StringConstants,
    arena: Arena,
    source: &[u8],
    name: &[u8],
    node: BorrowedNode<'_>,
    depth: usize,
) {
    if depth > MAX_OBJECT_DEPTH {
        return;
    }
    let node = unwrap_value(node, source);
    let folder = Folder { source, constants };
    if node.kind() != c"object" {
        if let Some(raw) = folder
            .fold(node, 0, false)
            .filter(|value| literal_text(value))
        {
            let raw = arena.store(Some(raw));
            let url = arena.store(folder.fold(node, 0, true));
            constants.push(arena.copy(name), raw, url);
        }
        return;
    }
    for member in node.named_children() {
        let folder = Folder { source, constants };
        match member.kind().to_bytes() {
            b"pair" => {
                let Some(key) = member.field(c"key") else {
                    continue;
                };
                let key = match key.kind().to_bytes() {
                    b"property_identifier" => {
                        folder.text(key).map(Cow::Borrowed)
                    }
                    b"string" => folder.string(key, 0, false).map(Cow::Owned),
                    _ => None,
                };
                if let (Some(key), Some(value)) =
                    (key.filter(|key| !key.is_empty()), member.field(c"value"))
                {
                    let name = [name, b".", key.as_ref()].concat();
                    record_value(
                        constants,
                        arena,
                        source,
                        &name,
                        value,
                        depth + 1,
                    );
                }
            }
            b"shorthand_property_identifier" => {
                if let Some(key) = folder.text(member)
                    && let Some(value) = constants.lookup(key, false)
                {
                    let url = constants
                        .lookup(key, true)
                        .map_or(ptr::null(), |value| value.as_ptr().cast());
                    let value = value.as_ptr().cast();
                    constants.push(
                        arena.copy(&[name, b".", key].concat()),
                        value,
                        url,
                    );
                }
            }
            _ => {}
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mori_url_fold_lang(language: c_int) -> bool {
    matches!(
        language,
        lang::PYTHON | lang::JAVASCRIPT | lang::TYPESCRIPT | lang::TSX
    )
}

/// # Safety
/// A non-null URL must be a live C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_url_has_literal_path(url: *const c_char) -> bool {
    // SAFETY: The caller supplies the live string or null.
    !url.is_null() && literal_path(unsafe { CStr::from_ptr(url).to_bytes() })
}

/// # Safety
/// The caller supplies a live tree node, source, and arena, and exclusively
/// lends its initialized constant map.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_url_fold_record_constant(
    node: &RawNode,
    source: *const u8,
    len: usize,
    arena: *mut c_void,
    constants: &mut StringConstants,
    name: *const c_char,
) {
    if node.is_null() || name.is_null() {
        return;
    }
    // SAFETY: C keeps the node and byte ranges valid throughout the call.
    unsafe {
        let name = CStr::from_ptr(name).to_bytes();
        if !name.is_empty() {
            record_value(
                constants,
                Arena(arena),
                std::slice::from_raw_parts(source, len),
                name,
                BorrowedNode::from_root(node),
                0,
            );
        }
    }
}

/// # Safety
/// The caller supplies a live tree node, source, arena, and constant map.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_url_fold_argument(
    node: &RawNode,
    source: *const u8,
    len: usize,
    arena: *mut c_void,
    constants: &StringConstants,
    url: bool,
    exact: bool,
) -> *const c_char {
    if node.is_null() {
        return ptr::null();
    }
    // SAFETY: C keeps the tree and source valid for the entire fold.
    let node = unsafe { BorrowedNode::from_root(node) };
    if !foldable(node) {
        return ptr::null();
    }
    let folder = Folder {
        source: unsafe { std::slice::from_raw_parts(source, len) },
        constants,
    };
    let arena = Arena(arena);
    let Some(folded) = folder.fold(node, 0, url) else {
        return ptr::null();
    };
    if url && let Some(rest) = folded.strip_prefix(UNKNOWN) {
        if rest.starts_with(b"/") && literal_path(rest) {
            return match folded {
                Cow::Borrowed(bytes) => bytes[UNKNOWN.len()..].as_ptr().cast(),
                Cow::Owned(_) => arena.copy(rest),
            };
        }
        if relative_path(rest) {
            return arena.copy(&rooted(rest));
        }
        return ptr::null();
    }
    arena.store(
        (literal_text(&folded) && (!exact || !folded.starts_with(UNKNOWN)))
            .then_some(folded),
    )
}
