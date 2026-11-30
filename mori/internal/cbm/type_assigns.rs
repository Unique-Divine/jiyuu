//! Match constructor assignments and Swift bindings in the unified walk.

use std::ptr;

use crate::native_tree::{BorrowedNode, RawNode};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Text {
    bytes: *const u8,
    len: usize,
}

impl From<&[u8]> for Text {
    fn from(text: &[u8]) -> Self {
        Self {
            bytes: text.as_ptr(),
            len: text.len(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TypeAssign {
    name: Text,
    type_name: Text,
    value_start_byte: u32,
    value_end_byte: u32,
    decl_end_byte: u32,
    scope_end_byte: u32,
    constructed: bool,
    swift_binding: bool,
}

fn c_string_bytes(text: &[u8]) -> &[u8] {
    text.split(|&byte| byte == 0).next().unwrap_or_default()
}

fn is_typed_factory(name: &[u8]) -> bool {
    let last = name.rsplit(|&byte| byte == b'.').next().unwrap_or(name);
    last.len() > 3
        && (last.starts_with(b"New") || last.starts_with(b"new"))
        && (last.ends_with(b"Client") || last.ends_with(b"Stub"))
}

fn constructor_type<'source>(
    node: BorrowedNode<'_>,
    source: &'source [u8],
    rust: bool,
) -> Option<&'source [u8]> {
    match node.kind().to_bytes() {
        b"new_expression" | b"object_creation_expression" => {
            let type_node = match node.field(c"type") {
                Some(ty) if ty.kind() == c"generic_type" => {
                    ty.indexed_children().next().unwrap_or(ty)
                }
                Some(ty) => ty,
                None => node.indexed_children().find(|child| {
                    matches!(
                        child.kind().to_bytes(),
                        b"identifier"
                            | b"type_identifier"
                            | b"simple_identifier"
                    )
                })?,
            };
            type_node.text(source)
        }
        b"call" | b"call_expression" => {
            let name = node
                .field(c"function")
                .or_else(|| node.indexed_children().next())?
                .text(source)?;
            let c_name = c_string_bytes(name);
            (c_name.first().is_some_and(u8::is_ascii_uppercase)
                || is_typed_factory(c_name))
            .then_some(name)
        }
        b"composite_literal" => node.field(c"type")?.text(source),
        b"struct_expression" if rust => node.field(c"name")?.text(source),
        _ => None,
    }
}

fn constructor_assignment(
    name: Option<BorrowedNode<'_>>,
    value: Option<BorrowedNode<'_>>,
    source: &[u8],
    rust: bool,
) -> Option<TypeAssign> {
    let name = name?.text(source)?;
    let type_name = constructor_type(value?, source, rust)?;
    if matches!(name.first(), None | Some(0))
        || matches!(type_name.first(), None | Some(0))
    {
        return None;
    }
    Some(TypeAssign {
        name: name.into(),
        type_name: type_name.into(),
        ..TypeAssign::default()
    })
}

fn swift_initializer(mut value: BorrowedNode<'_>) -> BorrowedNode<'_> {
    while matches!(
        value.kind().to_bytes(),
        b"try_expression" | b"await_expression"
    ) {
        let Some(inner) = value.named_children().last() else {
            break;
        };
        value = inner;
    }
    value
}

fn swift_binding(node: BorrowedNode<'_>, source: &[u8]) -> Option<TypeAssign> {
    let mut name = None;
    let mut annotation = None;
    let mut value = None;
    if node.kind() == c"parameter" {
        for (index, child) in node.indexed_children().enumerate() {
            if node.field_name_for_child(index as u32) == Some(c"name") {
                if child.kind() == c"simple_identifier" {
                    name = Some(child);
                } else {
                    annotation = Some(child);
                }
            }
        }
    } else {
        name = node.field(c"name").and_then(|pattern| {
            pattern
                .indexed_children()
                .find(|child| child.kind() == c"simple_identifier")
        });
        annotation = node
            .indexed_children()
            .find(|child| child.kind() == c"type_annotation")
            .and_then(|child| child.field(c"name"));
        value = node.field(c"value");
    }

    let initializer = value.map(swift_initializer);
    let call = initializer.is_some_and(|inner| {
        matches!(inner.kind().to_bytes(), b"call_expression" | b"call")
    });
    let type_name = annotation.and_then(|ty| ty.text(source)).or_else(|| {
        let value = value?;
        if value.kind() == c"array_literal" {
            return Some(b"[?]");
        }
        let initializer = initializer?;
        let name = constructor_type(initializer, source, false)?;
        // Under try or await, a qualified factory's result comes from call resolution.
        (initializer.same_as(value)
            || !c_string_bytes(name)
                .iter()
                .any(|byte| matches!(byte, b'.' | b'(')))
        .then_some(name)
    });
    if type_name.is_none() && !call {
        return None;
    }
    let value_range = value
        .filter(|_| call)
        .map(BorrowedNode::range)
        .unwrap_or_default();
    Some(TypeAssign {
        name: name?.text(source)?.into(),
        type_name: type_name.map(Text::from).unwrap_or_default(),
        value_start_byte: value_range.start as u32,
        value_end_byte: value_range.end as u32,
        decl_end_byte: node.range().end as u32,
        scope_end_byte: node
            .parent()
            .map_or(0, |parent| parent.range().end as u32),
        constructed: type_name.is_some() && call && annotation.is_none(),
        swift_binding: true,
    })
}

fn simple_name(node: &BorrowedNode<'_>) -> bool {
    matches!(node.kind().to_bytes(), b"identifier" | b"simple_identifier")
}

/// # Safety
/// C supplies a live node and its source and room for two output records.
/// Text spans borrow the source or static storage.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_type_assigns(
    node: &RawNode,
    source: *const u8,
    source_len: usize,
    assignment: bool,
    rust: bool,
    swift: bool,
    out: *mut [TypeAssign; 2],
) {
    // SAFETY: C owns the live tree and lends its source for this call.
    let node = unsafe { BorrowedNode::from_root(node) };
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    let general = if assignment {
        constructor_assignment(
            node.field(c"left").filter(simple_name),
            node.field(c"right").or_else(|| node.field(c"value")),
            source,
            rust,
        )
    } else {
        None
    };
    let specific = match node.kind().to_bytes() {
        b"short_var_declaration" | b"var_spec" => constructor_assignment(
            node.field(c"name").or_else(|| node.field(c"left")),
            node.field(c"value").or_else(|| node.field(c"right")),
            source,
            rust,
        ),
        b"variable_declarator" => constructor_assignment(
            node.field(c"name").filter(simple_name),
            node.field(c"value"),
            source,
            rust,
        ),
        b"let_declaration" if rust => constructor_assignment(
            node.field(c"pattern")
                .filter(|pattern| pattern.kind() == c"identifier"),
            node.field(c"value"),
            source,
            rust,
        ),
        b"parameter" | b"property_declaration" if swift => {
            swift_binding(node, source)
        }
        _ => None,
    };
    // SAFETY: C reserved both output slots. Generic assignments precede the
    // language-specific match, even when the same node matches both.
    unsafe {
        ptr::write(
            out,
            [general.unwrap_or_default(), specific.unwrap_or_default()],
        )
    };
}
