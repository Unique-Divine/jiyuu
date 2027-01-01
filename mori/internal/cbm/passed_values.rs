//! What a script file passes on, and what its variables are made of.
//!
//! Both are short texts that live with the file in the graph. A call on an
//! imported value follows them to the file that has the function.

use std::ffi::c_char;
use std::ptr::null;

use crate::native_imports::{path_last, strip_quotes};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strndup};

/// A longer text is left out: half a list would look like a whole one.
const LIMIT: usize = 4096;

fn plain_name(text: &[u8]) -> bool {
    !text.is_empty()
        && text
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
}

/// `name` or `object.name`, each part a plain name.
fn reference<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s [u8]> {
    let text = node.text(source)?;
    let known = match node.kind().to_bytes() {
        b"identifier" | b"shorthand_property_identifier" => plain_name(text),
        b"member_expression" => {
            let mut parts = text.split(|&b| b == b'.');
            parts.next().is_some_and(plain_name)
                && parts.next().is_some_and(plain_name)
                && parts.next().is_none()
        }
        _ => false,
    };
    known.then_some(text)
}

/// `*@selectors;area=mail@post`: every name of `./selectors`, and `mail` of
/// `./post` under the name `area`. `all=*@post` is the object of all names of
/// `./post`. After the `@` is the local name that the
/// import edge of this statement has. It is empty if the value is of this file:
/// `area=mail@`, `default=new Mailer@`.
fn passed_on(root: Node<'_>, source: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut own = Vec::new();
    for statement in root
        .children()
        .filter(|node| node.kind() == c"export_statement")
    {
        let path = match statement.field(c"source") {
            Some(path) => path
                .text(source)
                .map(|path| path_last(strip_quotes(path)))
                .filter(|path| !path.is_empty() && !path.contains(&b';')),
            None => Some(&b""[..]),
        };
        let Some(path) = path else {
            continue;
        };
        let out = if path.is_empty() { &mut own } else { &mut out };
        let mut add = |parts: &[&[u8]]| {
            if !out.is_empty() {
                out.push(b';');
            }
            out.extend(parts.iter().flat_map(|part| part.iter()));
            out.push(b'@');
            out.extend(path);
        };
        let clause = statement
            .children()
            .find(|node| node.kind() == c"export_clause");
        let Some(clause) = clause else {
            if path.is_empty() {
                // Only `export default` has a value.
                let value = statement.field(c"value").and_then(without_type);
                let text = value.map(|value| {
                    reference(value, source)
                        .filter(|name| plain_name(name))
                        .map_or_else(|| made_of(value, source), <[u8]>::to_vec)
                });
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    add(&[b"default=", &text]);
                }
                continue;
            }
            // `export * as all from` makes an object of the file.
            let object = statement
                .children()
                .find(|node| node.kind() == c"namespace_export");
            match object {
                Some(object) => {
                    let name =
                        object.named_child(0).and_then(|n| n.text(source));
                    if let Some(name) = name.filter(|name| plain_name(name)) {
                        add(&[name, b"=*"]);
                    }
                }
                None => add(&[b"*"]),
            }
            continue;
        };
        for specifier in clause
            .named_children()
            .filter(|node| node.kind() == c"export_specifier")
        {
            let name = specifier.field(c"name").and_then(|n| n.text(source));
            let alias = specifier.field(c"alias").and_then(|n| n.text(source));
            match (name, alias) {
                (Some(name), Some(alias))
                    if plain_name(name) && plain_name(alias) =>
                {
                    add(&[alias, b"=", name]);
                }
                (Some(name), None) if plain_name(name) => add(&[name]),
                _ => {}
            }
        }
    }
    // A long list of own names does not cost the names of other files.
    if !own.is_empty() && out.len() + own.len() < LIMIT {
        if !out.is_empty() {
            out.push(b';');
        }
        out.extend(own);
    }
    out
}

/// `load` in `load as Loader`, `load satisfies Loader` or `(load)`.
pub(crate) fn without_type(mut value: Node<'_>) -> Option<Node<'_>> {
    while matches!(
        value.kind().to_bytes(),
        b"as_expression"
            | b"satisfies_expression"
            | b"non_null_expression"
            | b"parenthesized_expression"
    ) {
        value = value.named_child(0)?;
    }
    Some(value)
}

/// `new Mailer`, or `{...base,near,far=other.far,own=}` for an object. Nothing
/// is known of the value of `own`, but it hides that of `base`. Empty if nothing
/// leads to a function.
fn made_of(value: Node<'_>, source: &[u8]) -> Vec<u8> {
    let Some(value) = without_type(value) else {
        return Vec::new();
    };
    if value.kind() == c"new_expression" {
        return value
            .field(c"constructor")
            .and_then(|class| reference(class, source))
            .map_or_else(Vec::new, |class| [b"new ", class].concat());
    }
    if value.kind() != c"object" {
        return Vec::new();
    }
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut leads = false;
    for member in value.named_children() {
        let part = match member.kind().to_bytes() {
            b"spread_element" => member
                .named_child(0)
                .and_then(|from| reference(from, source))
                .map(|from| [b"...", from].concat()),
            b"shorthand_property_identifier" => {
                reference(member, source).map(<[u8]>::to_vec)
            }
            b"pair" => {
                let key = member
                    .field(c"key")
                    .filter(|key| key.kind() == c"property_identifier")
                    .and_then(|key| key.text(source))
                    .filter(|key| plain_name(key));
                let from = member
                    .field(c"value")
                    .and_then(|from| reference(from, source))
                    .unwrap_or_default();
                key.map(|key| [key, b"=", from].concat())
            }
            b"method_definition" => member
                .field(c"name")
                .and_then(|name| name.text(source))
                .filter(|name| plain_name(name))
                .map(|name| [name, b"="].concat()),
            _ => None,
        };
        leads |= part.as_ref().is_some_and(|part| !part.ends_with(b"="));
        parts.extend(part);
    }
    if !leads {
        return Vec::new();
    }
    [b"{", parts.join(&b',').as_slice(), b"}"].concat()
}

/// # Safety
/// `arena` is live. The text is copied into it.
unsafe fn in_arena(arena: *mut Arena, text: &[u8]) -> *const c_char {
    if text.is_empty() || text.len() > LIMIT {
        return null();
    }
    // SAFETY: The caller lends the arena, and the length is that of the slice.
    unsafe { cbm_arena_strndup(arena, text.as_ptr().cast(), text.len()) }
}

/// # Safety
/// The caller keeps the tree, its source and the arena live during the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_passed_on(
    root: RawNode,
    arena: *mut Arena,
    source: *const c_char,
) -> *const c_char {
    // SAFETY: The source holds at least the bytes of its own tree.
    unsafe {
        let root = Node::from_root(&root);
        let text =
            std::slice::from_raw_parts(source.cast::<u8>(), root.range().end);
        in_arena(arena, &passed_on(root, text))
    }
}

/// # Safety
/// The caller keeps the tree, its source and the arena live during the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_made_of(
    value: RawNode,
    arena: *mut Arena,
    source: *const c_char,
) -> *const c_char {
    if value.is_null() {
        return null();
    }
    // SAFETY: The source holds at least the bytes up to the end of this node.
    unsafe {
        let value = Node::from_root(&value);
        let text =
            std::slice::from_raw_parts(source.cast::<u8>(), value.range().end);
        in_arena(arena, &made_of(value, text))
    }
}
