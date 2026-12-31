//! What another file needs to read the types of a Kotlin declaration: the imports
//! that they use, and the lambda that a function takes.

use std::ffi::c_char;

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_dsl_receiver::{function_type, only_parameter};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strndup};

const UNKNOWN: &[u8] = b"?";

/// The name of a type without `?`, parentheses and type arguments: `user_type` nodes
/// hold it, as in `Outer.Inner<T>?`.
fn named_type(mut node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    while node.kind() != c"user_type" {
        node = node.named_children().find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"user_type" | b"nullable_type" | b"parenthesized_type"
            )
        })?;
    }
    Some(node)
}

fn type_parts<'a>(
    ty: BorrowedNode<'a>,
    source: &'a [u8],
) -> impl Iterator<Item = &'a [u8]> {
    ty.named_children()
        .filter(|child| child.kind() == c"type_identifier")
        .filter_map(move |child| child.text(source))
}

fn first_part<'a>(ty: BorrowedNode<'a>, source: &'a [u8]) -> Option<&'a [u8]> {
    type_parts(named_type(ty)?, source).next()
}

fn declares(node: BorrowedNode<'_>, name: &[u8], source: &[u8]) -> bool {
    child_kind(node, c"type_identifier").and_then(|child| child.text(source))
        == Some(name)
}

/// Whether `name` is a type parameter of the declaration or of one around it.
fn is_type_parameter(
    declaration: BorrowedNode<'_>,
    name: &[u8],
    source: &[u8],
) -> bool {
    std::iter::successors(Some(declaration), |node| node.parent())
        .filter_map(|node| child_kind(node, c"type_parameters"))
        .any(|list| {
            list.named_children()
                .any(|parameter| declares(parameter, name, source))
        })
}

/// Whether a class around the declaration has a nested class `name`. The body of the
/// declaration itself does not count: a parent list does not see it.
fn is_nested_class(
    declaration: BorrowedNode<'_>,
    name: &[u8],
    source: &[u8],
) -> bool {
    std::iter::successors(declaration.parent(), |node| node.parent())
        .filter(|node| node.kind() != c"source_file")
        .flat_map(|node| {
            // A constructor property is beside the body, not in it.
            let body = child_kind(node, c"class_body");
            node.named_children()
                .chain(body.into_iter().flat_map(|body| body.named_children()))
                .collect::<Vec<_>>()
        })
        .any(|child| {
            matches!(
                child.kind().to_bytes(),
                b"class_declaration" | b"object_declaration" | b"type_alias"
            ) && declares(child, name, source)
        })
}

/// The type of a declaration's parameter or property: the last named child that is one.
fn declared_type(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    node.named_children().find(|child| {
        matches!(
            child.kind().to_bytes(),
            b"user_type"
                | b"nullable_type"
                | b"parenthesized_type"
                | b"function_type"
        )
    })
}

/// The function type of the last parameter, also through a `typealias` of this file.
/// Another name can be an alias too, so a reader takes a missing lambda for unknown.
fn block<'a>(
    function: BorrowedNode<'a>,
    source: &[u8],
) -> Option<BorrowedNode<'a>> {
    let parameter = child_kind(function, c"function_value_parameters")?
        .indexed_children()
        .rfind(|node| node.kind() == c"parameter")?;
    if let Some(found) = function_type(parameter) {
        return Some(found);
    }
    let name = first_part(declared_type(parameter)?, source)?;
    let root =
        std::iter::successors(Some(function), |node| node.parent()).last();
    root.into_iter()
        .flat_map(|root| root.named_children())
        .find(|node| {
            node.kind() == c"type_alias" && declares(*node, name, source)
        })
        // The parameters of an alias would need the arguments of its use.
        .filter(|alias| child_kind(*alias, c"type_parameters").is_none())
        .and_then(function_type)
}

fn receiver(function: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    child_kind(function, c"receiver_type")?
        .named_children()
        .next()
}

/// The parents of a class: `Pet` and `Named` in `class Dog : Pet(), Named by names`.
fn parents<'a>(
    class: BorrowedNode<'a>,
) -> impl Iterator<Item = BorrowedNode<'a>> {
    class
        .named_children()
        .filter(|node| node.kind() == c"delegation_specifier")
        .filter_map(|parent| {
            let node = parent.named_children().next()?;
            [Some(node), node.named_children().next()]
                .into_iter()
                .flatten()
                .find(|node| node.kind() == c"user_type")
        })
}

/// The types of a declaration that another file reads, by their outer names.
fn used_types<'a>(
    declaration: BorrowedNode<'a>,
    source: &[u8],
) -> Vec<BorrowedNode<'a>> {
    let mut types: Vec<_> = declared_type(declaration).into_iter().collect();
    types.extend(receiver(declaration));
    if let Some(variable) = child_kind(declaration, c"variable_declaration") {
        types.extend(declared_type(variable));
    }
    if let Some(list) = child_kind(declaration, c"function_value_parameters") {
        types.extend(list.named_children().filter_map(declared_type));
    }
    types.extend(parents(declaration));
    if let Some(function) = block(declaration, source) {
        types.extend(receiver(function));
        types.extend(only_parameter(function));
    }
    types
}

/// The imports of a file: each name with its path, and the packages of star imports.
#[derive(Default)]
struct Imports<'a> {
    named: Vec<(&'a [u8], &'a [u8])>,
    stars: Vec<&'a [u8]>,
}

impl<'a> Imports<'a> {
    fn of(node: BorrowedNode<'a>, source: &'a [u8]) -> Self {
        let mut imports = Self::default();
        let root =
            std::iter::successors(Some(node), |node| node.parent()).last();
        for header in root
            .and_then(|root| child_kind(root, c"import_list"))
            .into_iter()
            .flat_map(|list| list.named_children())
            .filter(|node| node.kind() == c"import_header")
        {
            let Some(path) = child_kind(header, c"identifier")
                .and_then(|node| node.text(source))
            else {
                continue;
            };
            if child_kind(header, c"wildcard_import").is_some() {
                imports.stars.push(path);
                continue;
            }
            let alias = child_kind(header, c"import_alias")
                .and_then(|node| child_kind(node, c"type_identifier"))
                .and_then(|node| node.text(source));
            let last = path.rsplit(|byte| *byte == b'.').next();
            if let Some(local) = alias.or(last) {
                imports.named.push((local, path));
            }
        }
        imports
    }

    /// The path that `name` stands for at a declaration. A nested class and a type
    /// parameter go before an import, and two imports of one name give nothing.
    fn path(
        &self,
        declaration: BorrowedNode<'_>,
        name: &[u8],
        source: &[u8],
    ) -> Option<&'a [u8]> {
        let mut found = self.named.iter().filter(|(local, _)| *local == name);
        let (_, path) = found.next()?;
        (found.next().is_none()
            && !is_type_parameter(declaration, name, source)
            && !is_nested_class(declaration, name, source))
        .then_some(*path)
    }
}

fn push_entry(out: &mut Vec<u8>, local: &[u8], path: &[u8]) {
    if !out.is_empty() {
        out.push(b'|');
    }
    out.extend_from_slice(local);
    out.push(b'=');
    out.extend_from_slice(path);
}

unsafe fn borrow<'a>(
    node: &'a RawNode,
    source: *const c_char,
    source_len: usize,
) -> (BorrowedNode<'a>, &'a [u8]) {
    // SAFETY: The caller lends the live tree and its source.
    unsafe {
        (
            BorrowedNode::from_root(node),
            std::slice::from_raw_parts(source.cast(), source_len),
        )
    }
}

/// The imports by name that the types of a declaration use, as `Pet=pets.Pet`, then
/// the star imports of the file, as `*=pets`. Null when there are none. A nested class
/// and a type parameter go before an import, so their names are left out.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_type_imports(
    arena: *mut Arena,
    node: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the tree, its source and the arena for this call.
    let (declaration, source) = unsafe { borrow(&node, source, source_len) };
    let types = used_types(declaration, source);
    let imports = Imports::of(declaration, source);
    let mut names: Vec<_> = types
        .into_iter()
        .filter_map(|ty| first_part(ty, source))
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut out = Vec::new();
    for name in names {
        if let Some(path) = imports.path(declaration, name, source) {
            push_entry(&mut out, name, path);
        }
    }
    for package in imports.stars {
        push_entry(&mut out, b"*", package);
    }
    if out.is_empty() {
        return std::ptr::null();
    }
    // SAFETY: The arena copies the text.
    unsafe { cbm_arena_strndup(arena, out.as_ptr().cast(), out.len()) }
}

/// The receiver of the lambda that a function takes last, and the type of its `it`.
/// Null when the declaration does not show such a lambda or `it`, empty for a lambda without a receiver, and `?`
/// for a type that depends on the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_lambda(
    arena: *mut Arena,
    node: RawNode,
    source: *const c_char,
    source_len: usize,
    receiver_out: &mut *const c_char,
    it_out: &mut *const c_char,
) {
    // SAFETY: The caller lends the tree, its source and the arena for this call.
    let (declaration, source) = unsafe { borrow(&node, source, source_len) };
    // SAFETY: The arena copies the text.
    let copy = |text: &[u8]| unsafe {
        cbm_arena_strndup(arena, text.as_ptr().cast(), text.len())
    };
    let name = |ty: BorrowedNode<'_>| {
        let parts: Vec<_> = named_type(ty)
            .into_iter()
            .flat_map(|ty| type_parts(ty, source))
            .collect();
        match parts.first() {
            Some(first) if !is_type_parameter(declaration, first, source) => {
                copy(&parts.join(&b'.'))
            }
            _ => copy(UNKNOWN),
        }
    };
    if let Some(function) = block(declaration, source) {
        *receiver_out = receiver(function).map_or_else(|| copy(b""), name);
        if let Some(ty) = only_parameter(function) {
            *it_out = name(ty);
        }
    }
}

/// The properties of a primary constructor, as `open:.pets.Dog|-hid:Dog`: a minus marks
/// a private one, and a dot starts a full name. The types see the nested classes of the
/// class itself, which its parents do not. Null when there are none.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_constructor_properties(
    arena: *mut Arena,
    class: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the tree, its source and the arena for this call.
    let (class, source) = unsafe { borrow(&class, source, source_len) };
    let Some(constructor) = child_kind(class, c"primary_constructor") else {
        return std::ptr::null();
    };
    let imports = Imports::of(class, source);
    let mut out = Vec::new();
    for parameter in constructor
        .named_children()
        .filter(|node| child_kind(*node, c"binding_pattern_kind").is_some())
    {
        let modifiers = child_kind(parameter, c"modifiers");
        let has = |text: &[u8]| {
            modifiers.is_some_and(|list| {
                list.named_children()
                    .any(|node| node.text(source) == Some(text))
            })
        };
        let (Some(name), Some(ty)) = (
            child_kind(parameter, c"simple_identifier")
                .and_then(|node| node.text(source)),
            declared_type(parameter).and_then(named_type),
        ) else {
            continue;
        };
        let parts: Vec<_> = type_parts(ty, source).collect();
        // The type of a `vararg` is that of an element, not that of the property.
        let Some((first, rest)) = parts.split_first().filter(|(first, _)| {
            !has(b"vararg") && !is_type_parameter(parameter, first, source)
        }) else {
            continue;
        };
        if !out.is_empty() {
            out.push(b'|');
        }
        if has(b"private") {
            out.push(b'-');
        }
        out.extend_from_slice(name);
        out.push(b':');
        if let Some(path) = imports.path(parameter, first, source) {
            out.push(b'.');
            out.extend_from_slice(path);
        } else {
            out.extend_from_slice(first);
        }
        for part in rest {
            out.push(b'.');
            out.extend_from_slice(part);
        }
    }
    if out.is_empty() {
        return std::ptr::null();
    }
    // SAFETY: The arena copies the text.
    unsafe { cbm_arena_strndup(arena, out.as_ptr().cast(), out.len()) }
}

/// The parents of a class by their names as written, as `C.Inner|Pet`. Null when there
/// are none.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_parents(
    arena: *mut Arena,
    class: RawNode,
    source: *const c_char,
    source_len: usize,
) -> *const c_char {
    // SAFETY: The caller lends the tree, its source and the arena for this call.
    let (class, source) = unsafe { borrow(&class, source, source_len) };
    let names: Vec<_> = parents(class)
        .map(|ty| type_parts(ty, source).collect::<Vec<_>>().join(&b'.'))
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        return std::ptr::null();
    }
    let out = names.join(&b'|');
    // SAFETY: The arena copies the text.
    unsafe { cbm_arena_strndup(arena, out.as_ptr().cast(), out.len()) }
}

/// The declared type of a property or function, and the receiver of an extension, both
/// by their outer names as written. Neither is a guess: without a written type both stay null.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_declared_type(
    arena: *mut Arena,
    node: RawNode,
    source: *const c_char,
    source_len: usize,
    type_out: &mut *const c_char,
    receiver_out: &mut *const c_char,
) {
    // SAFETY: The caller lends the tree, its source and the arena for this call.
    let (declaration, source) = unsafe { borrow(&node, source, source_len) };
    let copy = |ty: Option<BorrowedNode<'_>>| {
        let parts: Vec<_> = ty
            .and_then(named_type)
            .into_iter()
            .flat_map(|ty| type_parts(ty, source))
            .collect();
        match parts.first() {
            Some(first) if !is_type_parameter(declaration, first, source) => {
                let text = parts.join(&b'.');
                // SAFETY: The arena copies the text.
                unsafe {
                    cbm_arena_strndup(arena, text.as_ptr().cast(), text.len())
                }
            }
            _ => std::ptr::null(),
        }
    };
    *type_out = copy(declared_type(
        child_kind(declaration, c"variable_declaration").unwrap_or(declaration),
    ));
    *receiver_out = copy(receiver(declaration));
}
