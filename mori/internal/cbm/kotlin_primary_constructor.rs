//! The parameters of Kotlin constructors, for callers in other files.

use std::ffi::c_char;

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_type_imports::{
    Imports, declared_type, function_parameters, is_type_parameter, named_type,
    type_parts,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strndup};

/// The name of a type without `?`, parentheses and type arguments, as in `Outer.Inner`.
/// With the imports of the file it is `.pets.Outer.Inner` for an imported name. None for
/// a function type and a type parameter.
fn type_name(
    parameter: BorrowedNode<'_>,
    source: &[u8],
    imports: Option<&Imports<'_>>,
) -> Option<Vec<u8>> {
    let ty = named_type(declared_type(parameter)?)?;
    let mut parts: Vec<_> = type_parts(ty, source).collect();
    let first = *parts.first()?;
    if is_type_parameter(parameter, first, source) {
        return None;
    }
    let path =
        imports.and_then(|imports| imports.path(parameter, first, source));
    if let Some(path) = path {
        parts.splice(..1, [&b""[..], path]);
    }
    Some(parts.join(&b'.'))
}

/// One parameter as marks, name, `:` and type, as in `-=size:Int`. The marks are `~` for
/// a plain parameter or `-` for a private property, `=` for a default value and `*` for
/// a `vararg`. The type is `?` when it has no name, and `?(Int)` for a property that other
/// files see and that holds a function with this parameter.
fn entry(
    parameter: BorrowedNode<'_>,
    source: &[u8],
    imports: Option<&Imports<'_>>,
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
    let ty = type_name(parameter, source, imports);
    out.extend_from_slice(ty.as_deref().unwrap_or(b"?"));
    if ty.is_none()
        && !matches!(out[0], b'~' | b'-')
        && let Some(parameters) = function_parameters(parameter, source)
    {
        out.extend(parameters);
    }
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
/// none, also for a class that names no constructor. None for an object and for a class with
/// only secondary constructors. Another file needs the imports of this one to read the types.
pub(crate) fn primary_constructor(
    class: BorrowedNode<'_>,
    source: &[u8],
    imports: Option<&Imports<'_>>,
) -> Option<Vec<u8>> {
    if class.kind() == c"object_declaration"
        || class.kind() == c"companion_object"
    {
        return None;
    }
    // Without text it comes from a repair of the tree, and the class names no constructor.
    let constructor = child_kind(class, c"primary_constructor")
        .filter(|constructor| !constructor.range().is_empty());
    let Some(constructor) = constructor else {
        return (!has_secondary_constructor(class)).then(Vec::new);
    };
    let entries: Vec<_> = constructor
        .named_children()
        .filter(|child| child.kind() == c"class_parameter")
        .filter_map(|parameter| entry(parameter, source, imports))
        .collect();
    Some(entries.join(&b'|'))
}

/// The names of the parameters of a secondary constructor, joined by `|`.
fn secondary_constructor(node: BorrowedNode<'_>, source: &[u8]) -> Vec<u8> {
    let names: Vec<_> = child_kind(node, c"function_value_parameters")
        .into_iter()
        .flat_map(BorrowedNode::named_children)
        .filter(|child| child.kind() == c"parameter")
        .filter_map(|parameter| child_kind(parameter, c"simple_identifier"))
        .filter_map(|name| name.text(source))
        .collect();
    names.join(&b'|')
}

/// # Safety
///
/// The arena is live, and the source has this many bytes.
unsafe fn stored(
    arena: *mut Arena,
    source: *const c_char,
    source_len: usize,
    text: impl FnOnce(&[u8]) -> Option<Vec<u8>>,
) -> *const c_char {
    // SAFETY: The caller lends the source. The arena copies the text.
    unsafe {
        let source = std::slice::from_raw_parts(source.cast(), source_len);
        text(source).map_or(std::ptr::null(), |text| {
            cbm_arena_strndup(arena, text.as_ptr().cast(), text.len())
        })
    }
}

/// [`primary_constructor`] for the definition of the class. Null for none.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_primary_constructor(
    arena: *mut Arena,
    class: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the live tree, its source and the arena.
    unsafe {
        let class = BorrowedNode::from_root(&class);
        stored(arena, source, source_len, |source| {
            let imports = Imports::of(class, source);
            primary_constructor(class, source, Some(&imports))
        })
    }
}

/// [`secondary_constructor`] for its definition.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_secondary_constructor(
    arena: *mut Arena,
    constructor: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the live tree, its source and the arena.
    unsafe {
        let constructor = BorrowedNode::from_root(&constructor);
        stored(arena, source, source_len, |source| {
            Some(secondary_constructor(constructor, source))
        })
    }
}
