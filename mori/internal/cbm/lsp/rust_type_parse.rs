//! Read Rust types from syntax nodes and saved signature text.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_func, cbm_type_named, cbm_type_pointer,
    cbm_type_slice, cbm_type_unknown,
};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::cbm_arena_sprintf;
use crate::node_helpers::cbm_node_text;
use crate::rust_builtins::is_primitive;
use crate::rust_path::cbm_rust_path_normalize;
use crate::rust_rustdoc::cbm_type_reference;
use crate::ts_type_text::ffi::{
    cbm_type_template, cbm_type_tuple, cbm_type_type_param,
};

type ResolvePath =
    unsafe extern "C" fn(*mut c_void, *const c_char, bool) -> *const c_char;

struct NodeParser {
    ctx: *mut c_void,
    arena: *mut c_void,
    source: *const c_char,
    self_type: *const c_char,
    resolve_path: ResolvePath,
}

impl NodeParser {
    fn text(&self, node: Option<Node<'_>>) -> *const c_char {
        let raw = node.map_or(RawNode::NULL, |node| *node.as_raw());
        // SAFETY: The caller lends the matching live tree, source, and arena.
        unsafe { cbm_node_text(self.arena, raw, self.source) }
    }

    fn parse(&self, node: Option<Node<'_>>) -> Type {
        let Some(node) = node else {
            return unsafe { cbm_type_unknown() };
        };
        // SAFETY: The context, arena, source, and tree remain live for this parse.
        unsafe {
            let kind = node.kind().to_bytes();
            match kind {
                b"primitive_type"
                | b"type_identifier"
                | b"scoped_type_identifier" => {
                    let name = self.text(Some(node));
                    if name.is_null() {
                        return cbm_type_unknown();
                    }
                    let spelling = CStr::from_ptr(name).to_bytes();
                    if kind == b"primitive_type"
                        || (kind == b"type_identifier" && is_primitive(spelling))
                    {
                        return cbm_type_builtin(self.arena.cast(), name);
                    }
                    let qn = if spelling == b"Self"
                        && !self.self_type.is_null()
                        && kind == b"type_identifier"
                    {
                        self.self_type
                    } else {
                        (self.resolve_path)(
                            self.ctx,
                            name,
                            kind == b"scoped_type_identifier",
                        )
                    };
                    cbm_type_named(self.arena.cast(), qn)
                }
                b"reference_type" => {
                    let element = node
                        .field(c"type")
                        .or_else(|| node.named_children().last());
                    cbm_type_reference(self.arena, self.parse(element))
                }
                b"pointer_type" => {
                    let element = node
                        .field(c"type")
                        .or_else(|| node.named_children().last());
                    cbm_type_pointer(self.arena.cast(), self.parse(element))
                }
                b"array_type" | b"slice_type" => {
                    let element = node
                        .field(c"element")
                        .or_else(|| {
                            if kind == b"array_type" {
                                node.field(c"type")
                            } else {
                                None
                            }
                        })
                        .or_else(|| node.named_children().next());
                    cbm_type_slice(self.arena.cast(), self.parse(element))
                }
                b"tuple_type" => {
                    let mut elements = [null(); 16];
                    let mut count = 0;
                    for (index, child) in
                        node.named_children().take(elements.len()).enumerate()
                    {
                        elements[index] = self.parse(Some(child));
                        count = index + 1;
                    }
                    tuple(self.arena, &elements[..count])
                }
                b"unit_type" => {
                    cbm_type_builtin(self.arena.cast(), c"()".as_ptr())
                }
                b"never_type" => {
                    cbm_type_builtin(self.arena.cast(), c"!".as_ptr())
                }
                b"generic_type" => {
                    let head = self.text(
                        node.field(c"type")
                            .or_else(|| node.named_children().next()),
                    );
                    if head.is_null() {
                        return cbm_type_unknown();
                    }
                    let qn = (self.resolve_path)(self.ctx, head, true);
                    let mut types = [null(); 15];
                    let mut count = 0;
                    if let Some(args) = node.field(c"type_arguments") {
                        for (index, arg) in args
                            .named_children()
                            .filter(|arg| arg.kind() != c"lifetime")
                            .take(types.len())
                            .enumerate()
                        {
                            types[index] = self.parse(Some(arg));
                            count = index + 1;
                        }
                    }
                    if count == 0 {
                        cbm_type_named(self.arena.cast(), qn)
                    } else {
                        template(self.arena, qn, &types[..count])
                    }
                }
                b"function_type" => {
                    cbm_type_func(self.arena.cast(), null(), null(), null())
                }
                b"dynamic_type" | b"abstract_type" => self.parse(
                    node.field(c"trait")
                        .or_else(|| node.named_children().next()),
                ),
                b"bounded_type" | b"parenthesized_type" => {
                    self.parse(node.named_children().next())
                }
                _ => cbm_type_unknown(),
            }
        }
    }
}

/// # Safety
/// The caller lends the live context, arena, tree, and its matching source.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_parse_type_node(
    ctx: *mut c_void,
    arena: *mut c_void,
    source: *const c_char,
    self_type: *const c_char,
    node: &RawNode,
    resolve_path: ResolvePath,
) -> Type {
    let parser = NodeParser {
        ctx,
        arena,
        source,
        self_type,
        resolve_path,
    };
    parser.parse((!node.is_null()).then(|| unsafe { Node::from_root(node) }))
}

/// # Safety
/// The arena and elements must be live. Constructors copy the pointer array.
unsafe fn tuple(arena: *mut c_void, elements: &[Type]) -> Type {
    unsafe {
        match elements {
            [] => cbm_type_builtin(arena.cast(), c"()".as_ptr()),
            [single] => *single,
            _ => {
                ffi_output::written(elements.as_ptr(), elements.len());
                cbm_type_tuple(arena, elements.as_ptr(), elements.len() as c_int)
            }
        }
    }
}

/// # Safety
/// The arena, qualified name, and elements must be live. The constructor
/// copies the name and pointer array.
unsafe fn template(
    arena: *mut c_void,
    name: *const c_char,
    elements: &[Type],
) -> Type {
    unsafe {
        ffi_output::written(elements.as_ptr(), elements.len());
        cbm_type_template(
            arena,
            name,
            elements.as_ptr(),
            elements.len() as c_int,
        )
    }
}

fn skip_spaces(mut text: &[u8]) -> &[u8] {
    while let Some(rest) = text.strip_prefix(b" ") {
        text = rest;
    }
    text
}

fn after_lifetime(text: &[u8]) -> &[u8] {
    let end = text
        .iter()
        .take_while(|&&byte| {
            // SAFETY: ctype accepts values in the unsigned-char range.
            byte == b'_' || unsafe { libc::isalnum(byte.into()) != 0 }
        })
        .count();
    &text[end..]
}

fn strip_binder(text: &[u8]) -> &[u8] {
    let mut depth = 1_usize;
    for (index, &byte) in text.iter().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return &text[index + 1..];
                }
            }
            _ => {}
        }
    }
    &[]
}

fn type_items(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut depth = 0_i64;
    text.split(move |&byte| match byte {
        b'<' | b'(' | b'[' => {
            depth += 1;
            false
        }
        b'>' | b')' | b']' => {
            depth -= 1;
            false
        }
        b',' => depth == 0,
        _ => false,
    })
}

struct TextParser {
    arena: *mut c_void,
    module: *const c_char,
    parameters: *const *const c_char,
}

impl TextParser {
    fn parse_items<'a>(
        &self,
        items: impl Iterator<Item = &'a [u8]>,
        types: &mut [Type; 15],
    ) -> usize {
        let mut count = 0;
        for (index, text) in items.take(types.len()).enumerate() {
            types[index] = self.parse(text);
            count = index + 1;
        }
        count
    }

    fn is_parameter(&self, name: &[u8]) -> bool {
        if self.parameters.is_null() {
            return false;
        }
        let mut entry = self.parameters;
        // SAFETY: The caller lends a null-terminated array of live C strings.
        unsafe {
            while !(*entry).is_null() {
                if CStr::from_ptr(*entry).to_bytes() == name {
                    return true;
                }
                entry = entry.add(1);
            }
        }
        false
    }

    fn parse(&self, text: &[u8]) -> Type {
        if text.is_empty() {
            return unsafe { cbm_type_unknown() };
        }
        let start = text
            .iter()
            .position(|byte| !matches!(byte, b' ' | b'\t'))
            .unwrap_or(text.len());
        let mut text = &text[start..];
        if let Some(binder) = text.strip_prefix(b"for<") {
            text = skip_spaces(strip_binder(binder));
            if text.is_empty() {
                return unsafe { cbm_type_unknown() };
            }
        }
        // SAFETY: ctype accepts values in the unsigned-char range.
        if let [b'\'', first, ..] = text
            && (*first == b'_' || unsafe { libc::isalpha((*first).into()) != 0 })
        {
            text = skip_spaces(after_lifetime(&text[1..]));
            if text.is_empty() {
                return unsafe { cbm_type_unknown() };
            }
        }

        // SAFETY: The caller lends the arena and module for the full parse.
        unsafe {
            if let Some(mut inner) = text.strip_prefix(b"&") {
                if let Some(lifetime) = inner.strip_prefix(b"'") {
                    inner = after_lifetime(lifetime);
                }
                let inner = skip_spaces(inner);
                let inner = inner.strip_prefix(b"mut ").unwrap_or(inner);
                return cbm_type_reference(self.arena, self.parse(inner));
            }
            if let Some(inner) = text.strip_prefix(b"*") {
                let inner = inner
                    .strip_prefix(b"const ")
                    .or_else(|| inner.strip_prefix(b"mut "))
                    .unwrap_or(inner);
                return cbm_type_pointer(self.arena.cast(), self.parse(inner));
            }
            if let [b'[', contents @ .., b']'] = text {
                let mut inner = contents;
                if let Some(semi) = inner.iter().position(|&byte| byte == b';') {
                    inner = &inner[..semi];
                    while let [rest @ .., last] = inner {
                        if rest.is_empty() || libc::isspace((*last).into()) == 0
                        {
                            break;
                        }
                        inner = rest;
                    }
                }
                return cbm_type_slice(self.arena.cast(), self.parse(inner));
            }
            if matches!(text, b"()" | b"!") {
                let name = if text == b"()" { c"()" } else { c"!" };
                return cbm_type_builtin(self.arena.cast(), name.as_ptr());
            }
            if let [b'(', inner @ .., b')'] = text {
                let mut items = type_items(inner).peekable();
                let first = items.next().unwrap_or_default();
                if items.peek().is_none() {
                    return self.parse(inner);
                }
                let items = std::iter::once(first)
                    .chain(items)
                    .map(skip_spaces)
                    .filter(|item| !item.is_empty());
                let mut types = [null(); 15];
                let count = self.parse_items(items, &mut types);
                return tuple(self.arena, &types[..count]);
            }
            if let Some(inner) = text.strip_suffix(b">")
                && let Some(open) = inner.iter().position(|&byte| byte == b'<')
            {
                let items = type_items(&inner[open + 1..])
                    .map(skip_spaces)
                    .filter(|item| !item.is_empty() && !item.starts_with(b"'"));
                let mut types = [null(); 15];
                let count = self.parse_items(items, &mut types);
                let head = &text[..open];
                let name =
                    CString::new(head).expect("head comes from C string text");
                let name = ffi_output::c_str(&name);
                return if is_primitive(head) {
                    cbm_type_builtin(self.arena.cast(), name)
                } else {
                    template(self.arena, name, &types[..count])
                };
            }

            let name =
                CString::new(text).expect("type comes from C string text");
            let name = ffi_output::c_str(&name);
            if is_primitive(text) {
                return cbm_type_builtin(self.arena.cast(), name);
            }
            if self.is_parameter(text) {
                return cbm_type_type_param(self.arena, name);
            }
            let qn = if text.windows(2).any(|bytes| bytes == b"::") {
                cbm_rust_path_normalize(self.arena, name)
            } else if text == b"Self" || text.contains(&b'.') {
                name
            } else {
                cbm_arena_sprintf(
                    self.arena.cast(),
                    c"%s.%s".as_ptr(),
                    self.module,
                    name,
                )
            };
            cbm_type_named(self.arena.cast(), qn)
        }
    }
}

/// # Safety
/// The caller lends a live arena, nullable C strings, and a nullable,
/// null-terminated array of type parameter names.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_parse_type_text(
    arena: *mut c_void,
    text: *const c_char,
    module: *const c_char,
    parameters: *const *const c_char,
) -> Type {
    let parser = TextParser {
        arena,
        module,
        parameters,
    };
    let text = if text.is_null() {
        &[]
    } else {
        // SAFETY: The caller lends the input C string for the parse.
        unsafe { CStr::from_ptr(text) }.to_bytes()
    };
    parser.parse(text)
}
