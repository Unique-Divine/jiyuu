//! GraphQL SDL extraction using the parser and grammar already linked by Mori.

#[cfg(feature = "c-backend")]
use std::ffi::c_void;
use std::ffi::{CStr, c_char, c_int};

use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, cbm_arena_strndup};

#[cfg(feature = "c-backend")]
type SchemaEmit = unsafe extern "C" fn(*mut c_void, bool, FieldSpans);

#[repr(C)]
#[derive(Default)]
struct Span {
    start: u32,
    end: u32,
    present: bool,
}

#[repr(C)]
struct FieldSpans {
    name: Span,
    field_type: Span,
}

#[cfg(feature = "c-backend")]
unsafe extern "C" {
    fn cbm_graphql_set_schema_extractor(
        extract: unsafe extern "C" fn(RawNode, SchemaEmit, *mut c_void),
    );
}

unsafe fn child_span(node: RawNode, name: &CStr) -> Span {
    // SAFETY: All nodes returned by Tree-sitter borrow the callback's live tree.
    let span = unsafe {
        node.field(name)
            .or_else(|| node.child_of_kind(name))
            .map(|child| child.range())
    };
    match span {
        Some(range) => Span {
            start: range.start as u32,
            end: range.end as u32,
            present: true,
        },
        None => Span::default(),
    }
}

/// Read the name and type spans of a GraphQL field definition.
///
/// # Safety
/// The node must borrow a live GraphQL field definition.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_graphql_extract_field_spans(
    node: RawNode,
) -> FieldSpans {
    // SAFETY: The C extractor lends a valid field node for this call.
    unsafe {
        FieldSpans {
            name: child_span(node, c"name"),
            field_type: child_span(node, c"type"),
        }
    }
}

#[cfg(feature = "c-backend")]
unsafe fn schema_root_rows(
    node: RawNode,
    emit: SchemaEmit,
    context: *mut c_void,
) {
    // SAFETY: The extractor lends the tree and emitter for a synchronous walk.
    unsafe {
        for child in node.named_children() {
            if child.is(c"root_operation_type_definition") {
                let name = child_span(child, c"operation_type");
                let field_type = child_span(child, c"named_type");
                if name.present && field_type.present {
                    emit(context, false, FieldSpans { name, field_type });
                }
            }
        }
    }
}

#[cfg(feature = "c-backend")]
unsafe fn walk_schema(
    node: RawNode,
    depth: u8,
    emit: SchemaEmit,
    context: *mut c_void,
) {
    // SAFETY: All children borrow the same live tree and emission is synchronous.
    unsafe {
        for child in node.named_children() {
            if child.is(c"schema_definition") {
                emit(
                    context,
                    true,
                    FieldSpans {
                        name: Span::default(),
                        field_type: Span::default(),
                    },
                );
                schema_root_rows(child, emit, context);
            } else if child.is(c"schema_extension") {
                schema_root_rows(child, emit, context);
            } else if depth > 1 {
                walk_schema(child, depth - 1, emit, context);
            }
        }
    }
}

#[cfg(feature = "c-backend")]
unsafe extern "C" fn schema_roots(
    node: RawNode,
    emit: SchemaEmit,
    context: *mut c_void,
) {
    // SAFETY: C lends the root, emitter and context for the duration of this call.
    // Walk source_file > document > definition > type_system_definition.
    unsafe { walk_schema(node, 4, emit, context) };
}

#[derive(Clone, Copy)]
enum State {
    Code,
    Comment,
    String,
    Block,
}

/// Length of the GraphQL string escape after its backslash, if it is legal.
fn escape_len(rest: &[u8]) -> Option<usize> {
    fn hex(digits: &[u8]) -> Option<u32> {
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }
    match rest {
        [b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't', ..] => Some(1),
        [b'u', b'{', digits @ ..] => {
            let end = digits.iter().position(|&byte| byte == b'}')?;
            char::from_u32(hex(&digits[..end])?).map(|_| end + 3)
        }
        [b'u', digits @ ..] => match hex(digits.get(..4)?)? {
            0xD800..=0xDBFF => {
                let trail = digits[4..].strip_prefix(b"\\u")?.get(..4)?;
                matches!(hex(trail)?, 0xDC00..=0xDFFF).then_some(11)
            }
            unit => char::from_u32(unit).map(|_| 5),
        },
        _ => None,
    }
}

/// Mask in place and report whether every quoted-string escape is legal.
fn mask_string_escapes(source: &mut [u8]) -> bool {
    let mut valid = true;
    let mut state = State::Code;
    let mut index = 0;
    while index < source.len() {
        let byte = source[index];
        match state {
            State::Code if byte == b'#' => state = State::Comment,
            State::Code if source[index..].starts_with(b"\"\"\"") => {
                index += 2;
                state = State::Block;
            }
            State::Code if byte == b'"' => state = State::String,
            State::Comment if byte == b'\n' => state = State::Code,
            State::String if byte == b'\\' => {
                if let Some(len) = escape_len(&source[index + 1..]) {
                    source[index..=index + len].fill(b' ');
                    index += len + 1;
                    continue;
                }
                valid = false;
                if let Some(next) = source.get_mut(index + 1)
                    && *next != b'\n'
                {
                    *next = b' ';
                    source[index] = b' ';
                    index += 1;
                }
            }
            State::String if byte == b'"' || byte == b'\n' => {
                state = State::Code
            }
            State::String | State::Block if byte == b'#' => source[index] = b' ',
            State::Block if byte == b'\\' => {
                source[index] = b' ';
                if source[index + 1..].starts_with(b"\"\"\"") {
                    source[index + 1..index + 4].fill(b' ');
                    index += 3;
                }
            }
            State::Block if source[index..].starts_with(b"\"\"\"") => {
                index += 2;
                state = State::Code;
            }
            _ => {}
        }
        index += 1;
    }
    valid
}

/// Mask string escapes and hashes in a same-length copy of GraphQL input.
/// The vendored grammar can mistake them for quotes and comments. Blanking
/// keeps node offsets on the original source, which extraction still reads.
///
/// # Safety
/// A non-null source of positive length must be readable for that length.
/// The arena must be live and exclusive; any returned copy borrows it.
/// `valid` must be null or writable. It receives whether every quoted-string
/// escape is legal GraphQL.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_graphql_mask_string_escapes(
    arena: *mut Arena,
    source: *const c_char,
    len: c_int,
    valid: *mut bool,
) -> *const c_char {
    // SAFETY: The caller lends either null or a writable bool.
    let valid = unsafe { valid.as_mut() };
    let report = |ok| {
        if let Some(valid) = valid {
            *valid = ok;
        }
    };
    if source.is_null() || len <= 0 {
        report(true);
        return source;
    }
    let len = len as usize;
    // SAFETY: The input remains readable for len bytes, even without a trailing NUL.
    let input = unsafe { std::slice::from_raw_parts(source.cast::<u8>(), len) };
    if !input.iter().any(|byte| matches!(byte, b'\\' | b'#')) {
        report(true);
        return source;
    }
    // SAFETY: The live arena returns a disjoint NUL-terminated copy or null.
    let masked = unsafe { cbm_arena_strndup(arena, source, len) };
    if masked.is_null() {
        report(false);
        return source;
    }
    // SAFETY: The copied len bytes are writable. Leave the terminating NUL untouched.
    report(mask_string_escapes(unsafe {
        std::slice::from_raw_parts_mut(masked.cast::<u8>(), len)
    }));
    masked
}

/// Install the GraphQL operation-root extractor.
/// # Safety
///
/// Call during process startup, before other threads can extract files or
/// install callbacks.
#[cfg(feature = "c-backend")]
pub unsafe fn register() {
    // SAFETY: The executable registers the callback before extractor threads start.
    unsafe { cbm_graphql_set_schema_extractor(schema_roots) };
}

#[cfg(test)]
mod tests {
    use super::mask_string_escapes;

    #[test]
    fn masks_escapes_without_shifting_source_spans() {
        let mut source = br##"# quote "\" stays
"One \"two\"" """Block \""" stays""" "\u00e9""##
            .to_vec();
        assert!(mask_string_escapes(&mut source));
        assert_eq!(
            source,
            br##"# quote "\" stays
"One   two  " """Block      stays""" "      ""##
        );
    }

    #[test]
    fn reports_illegal_string_escapes() {
        for legal in [
            r#""\" \\ \/ \b \f \n \r \t \u00e9 \u{1F600} \uD83D\uDE00""#,
            r#""""raw \q \u12""" # comment \q"#,
        ] {
            assert!(mask_string_escapes(&mut legal.as_bytes().to_vec()));
        }
        for illegal in [
            r#""\q""#,
            r#""\u12G4""#,
            r#""\u{}""#,
            r#""\u{110000}""#,
            r#""\uD83D""#,
            r#""\uDE00""#,
            r#""\"#,
        ] {
            assert!(
                !mask_string_escapes(&mut illegal.as_bytes().to_vec()),
                "{illegal}"
            );
        }
    }
}
