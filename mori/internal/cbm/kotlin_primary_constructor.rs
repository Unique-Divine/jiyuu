//! The parameters of a Kotlin primary constructor, for callers in other files.

use std::ffi::c_char;

use crate::kotlin_ast_signature::child_kind;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strndup};

/// The name of a type as written, without `?`, parentheses and type arguments. None for
/// a function type.
fn type_name(ty: BorrowedNode<'_>, source: &[u8]) -> Option<Vec<u8>> {
    let mut ty = ty;
    while ty.kind() != c"user_type" {
        ty = ty.named_children().find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"user_type" | b"nullable_type" | b"parenthesized_type"
            )
        })?;
    }
    let parts: Vec<_> = ty
        .named_children()
        .filter(|child| child.kind() == c"type_identifier")
        .filter_map(|child| child.text(source))
        .collect();
    (!parts.is_empty()).then(|| parts.join(&b'.'))
}

/// Whether `name` is a type parameter of the class or of one around it.
fn is_type_parameter(
    class: BorrowedNode<'_>,
    name: &[u8],
    source: &[u8],
) -> bool {
    std::iter::successors(Some(class), |node| node.parent())
        .filter_map(|node| child_kind(node, c"type_parameters"))
        .flat_map(BorrowedNode::named_children)
        .filter_map(|parameter| child_kind(parameter, c"type_identifier"))
        .any(|parameter| parameter.text(source) == Some(name))
}

/// One parameter as marks, name, `:` and type, as in `-=size:Int`. The marks are `~` for
/// a plain parameter or `-` for a private property, `=` for a default value and `*` for
/// a `vararg`. The type is `?` when it has no name.
fn entry(
    class: BorrowedNode<'_>,
    parameter: BorrowedNode<'_>,
    source: &[u8],
) -> Option<Vec<u8>> {
    let modifiers = child_kind(parameter, c"modifiers");
    let has = |text: &[u8]| {
        modifiers.is_some_and(|list| {
            list.named_children()
                .any(|node| node.text(source) == Some(text))
        })
    };
    let name = child_kind(parameter, c"simple_identifier")?.text(source)?;
    let mut out = Vec::new();
    if child_kind(parameter, c"binding_pattern_kind").is_none() {
        out.push(b'~');
    } else if has(b"private") {
        out.push(b'-');
    }
    if parameter.children().any(|child| child.kind() == c"=") {
        out.push(b'=');
    }
    if has(b"vararg") {
        out.push(b'*');
    }
    out.extend_from_slice(name);
    out.push(b':');
    let ty = parameter
        .named_children()
        .find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"user_type" | b"nullable_type" | b"parenthesized_type"
            )
        })
        .and_then(|ty| type_name(ty, source))
        .filter(|name| !is_type_parameter(class, name, source));
    out.extend_from_slice(ty.as_deref().unwrap_or(b"?"));
    Some(out)
}

fn has_secondary_constructor(class: BorrowedNode<'_>) -> bool {
    [c"class_body", c"enum_class_body"]
        .into_iter()
        .filter_map(|kind| child_kind(class, kind))
        .flat_map(BorrowedNode::named_children)
        .any(|member| member.kind() == c"secondary_constructor")
}

/// The parameters of the primary constructor in order, joined by `|`. Empty when it takes
/// none, also for a class that names no constructor. Null for a class with only secondary
/// constructors.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_primary_constructor(
    arena: *mut Arena,
    class: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the live tree and its source.
    let (class, source) = unsafe {
        (
            BorrowedNode::from_root(&class),
            std::slice::from_raw_parts(source.cast::<u8>(), source_len),
        )
    };
    let entries: Vec<_> = match child_kind(class, c"primary_constructor") {
        Some(constructor) => constructor
            .named_children()
            .filter(|child| child.kind() == c"class_parameter")
            .filter_map(|parameter| entry(class, parameter, source))
            .collect(),
        None if has_secondary_constructor(class) => return std::ptr::null(),
        None => Vec::new(),
    };
    let text = entries.join(&b'|');
    // SAFETY: The arena copies the text.
    unsafe { cbm_arena_strndup(arena, text.as_ptr().cast(), text.len()) }
}
