//! Where a parameter or a local variable hides an import of a script file.

use std::ffi::{CStr, c_char, c_void};
use std::ops::Range;

use crate::native_tree::{BorrowedNode as Node, RawNode, TreeCursor};

/// The nearest node around `node` that `is_scope` is true for.
fn around(node: Node<'_>, is_scope: impl Fn(&[u8]) -> bool) -> Range<usize> {
    let mut node = node;
    while let Some(parent) = node.parent() {
        node = parent;
        if is_scope(node.kind().to_bytes()) {
            break;
        }
    }
    node.range()
}

fn is_function(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"function_declaration"
            | b"function_expression"
            | b"generator_function"
            | b"generator_function_declaration"
            | b"arrow_function"
            | b"method_definition"
    )
}

fn is_block(kind: &[u8]) -> bool {
    is_function(kind)
        || matches!(
            kind,
            b"statement_block"
                | b"switch_body"
                | b"for_statement"
                | b"class_static_block"
        )
}

/// The part of the file in which `name` has the meaning that it gets here.
/// `None` if it gets none: it is read, assigned or imported.
fn scope(name: Node<'_>) -> Option<Range<usize>> {
    let mut node = name;
    loop {
        let parent = node.parent()?;
        let is =
            |part: Option<Node<'_>>| part.is_some_and(|part| part.same_as(node));
        match parent.kind().to_bytes() {
            b"object_pattern" | b"array_pattern" | b"rest_pattern" => {}
            b"pair_pattern" if is(parent.field(c"value")) => {}
            b"object_assignment_pattern" | b"assignment_pattern"
                if is(parent.children().next()) => {}
            b"required_parameter" | b"optional_parameter"
                if is(parent.field(c"pattern")) => {}
            b"formal_parameters" => return Some(parent.parent()?.range()),
            b"variable_declarator" if is(parent.field(c"name")) => {
                let declaration = parent.parent()?;
                return Some(if declaration.kind() == c"variable_declaration" {
                    around(declaration, is_function)
                } else {
                    around(declaration, is_block)
                });
            }
            b"for_in_statement" if is(parent.field(c"left")) => {
                parent.field(c"kind")?;
                return Some(parent.range());
            }
            b"arrow_function" | b"catch_clause"
                if is(parent.field(c"parameter")) =>
            {
                return Some(parent.range());
            }
            b"function_expression" | b"generator_function" | b"class"
                if is(parent.field(c"name")) =>
            {
                return Some(parent.range());
            }
            b"function_declaration"
            | b"generator_function_declaration"
            | b"class_declaration"
            | b"abstract_class_declaration"
            | b"enum_declaration"
                if is(parent.field(c"name")) =>
            {
                return Some(around(parent, is_block));
            }
            _ => return None,
        }
        node = parent;
    }
}

fn word_byte(byte: Option<&u8>) -> bool {
    byte.is_some_and(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 128..)
    })
}

/// Whether the text has `name` in a place that is not before a dot. Each place
/// that hides it is one of them, so most files need no look at their tree.
fn can_be_hidden(source: &[u8], name: &[u8]) -> bool {
    let places = source
        .windows(name.len())
        .enumerate()
        .filter(|(at, text)| {
            *text == name
                && !word_byte(at.checked_sub(1).map(|at| &source[at]))
                && !word_byte(source.get(at + name.len()))
        })
        .filter(|(at, _)| source.get(at + name.len()) != Some(&b'.'));
    // The first one is the `import` statement itself.
    places.take(2).count() == 2
}

type Emit = unsafe extern "C" fn(*mut c_void, *const c_char, u32, u32);

/// Calls `emit` with each of `names` that a declaration hides, and with the
/// bytes of the file where it does so.
///
/// # Safety
/// The caller keeps the tree, its source and the names live during the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_hidden_names(
    root: RawNode,
    source: *const c_char,
    names: *const *const c_char,
    count: usize,
    context: *mut c_void,
    emit: Emit,
) {
    // SAFETY: The source holds at least the bytes of its own tree, and there
    // are `count` names.
    let (source, mut names) = unsafe {
        let end = Node::from_root(&root).range().end;
        let source = std::slice::from_raw_parts(source.cast::<u8>(), end);
        let names = std::slice::from_raw_parts(names, count);
        (
            source,
            names
                .iter()
                .map(|name| CStr::from_ptr(*name))
                .collect::<Vec<_>>(),
        )
    };
    names.retain(|name: &&CStr| {
        !name.is_empty() && can_be_hidden(source, name.to_bytes())
    });
    if names.is_empty() {
        return;
    }
    // SAFETY: The tree is live through this walk.
    let mut cursor = unsafe { TreeCursor::new(root) };
    loop {
        let raw = cursor.node();
        // SAFETY: The cursor and its nodes borrow the live tree.
        let node = unsafe { Node::from_root(&raw) };
        let name = matches!(
            node.kind().to_bytes(),
            b"identifier"
                | b"type_identifier"
                | b"shorthand_property_identifier_pattern"
        )
        .then(|| node.text(source))
        .flatten()
        .and_then(|text| names.iter().find(|name| name.to_bytes() == text));
        if let Some((name, scope)) = name.zip(name.and_then(|_| scope(node))) {
            // SAFETY: The caller accepts its own context and names.
            unsafe {
                emit(
                    context,
                    name.as_ptr(),
                    scope.start as u32,
                    scope.end as u32,
                );
            }
        }
        if cursor.first_child() {
            continue;
        }
        while !cursor.next_sibling() {
            if !cursor.parent() {
                return;
            }
        }
    }
}
