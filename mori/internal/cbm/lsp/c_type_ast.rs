//! Type AST dispatch and declaration type selection for the C-family resolver.

use std::ffi::{c_char, c_void};

use crate::c_declarator_type::cbm_rust_c_parse_declarator_type;
use crate::c_name_lookup::{TypeNameLookup, cbm_rust_c_resolve_type_name};
use crate::c_qualified_name::{
    cbm_rust_c_build_qn, cbm_rust_c_parse_qualified_type,
};
use crate::c_template_type::{
    TemplateTypeParser, cbm_rust_c_parse_template_type,
};
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;
use crate::node_helpers::cbm_node_text;

#[repr(C)]
struct TypeAstParser {
    template: TemplateTypeParser,
    names: TypeNameLookup,
    evaluate: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
    anonymous_struct: unsafe extern "C" fn(*mut Arena) -> Type,
}

impl TypeAstParser {
    /// The node borrows the source tree passed to this parser.
    unsafe fn text(&self, node: BorrowedNode<'_>) -> *const c_char {
        // SAFETY: The source matches the node and the arena owns the copy.
        unsafe {
            cbm_node_text(
                self.template.arena.cast(),
                *node.as_raw(),
                self.template.source,
            )
        }
    }

    /// The native parser state and source tree must remain live across callbacks.
    unsafe fn parse(&self, node: BorrowedNode<'_>) -> Type {
        let template = &self.template;
        let arena = template.arena.cast();
        let kind = node.kind().to_bytes();
        // SAFETY: The caller lends live parser state, nodes, and corresponding source.
        unsafe {
            match kind {
                b"primitive_type" | b"sized_type_specifier" => {
                    let text = self.text(node);
                    if text.is_null() {
                        cbm_type_unknown()
                    } else {
                        cbm_type_builtin(arena, text)
                    }
                }
                b"type_identifier" => {
                    cbm_rust_c_resolve_type_name(&self.names, self.text(node))
                }
                b"qualified_identifier" | b"scoped_type_identifier" => {
                    if let Some(name) = node.field(c"name")
                        && name.kind() == c"template_type"
                    {
                        let scope = node
                            .field(c"scope")
                            .map_or(RawNode::NULL, |scope| *scope.as_raw());
                        return cbm_rust_c_parse_template_type(
                            template,
                            *name.as_raw(),
                            scope,
                            true,
                        );
                    }
                    cbm_rust_c_parse_qualified_type(
                        template.arena,
                        template.registry,
                        template.source,
                        *node.as_raw(),
                        template.native,
                        template.namespace_alias,
                    )
                }
                b"template_type" => cbm_rust_c_parse_template_type(
                    template,
                    *node.as_raw(),
                    RawNode::NULL,
                    false,
                ),
                b"decltype" => {
                    let Some(expression) = node.named_children().next() else {
                        return cbm_type_unknown();
                    };
                    written(expression.as_raw(), 1);
                    (self.evaluate)(template.native, expression.as_raw())
                }
                b"struct_specifier" | b"class_specifier" | b"enum_specifier" => {
                    if let Some(name) = node.field(c"name") {
                        let spelling = self.text(name);
                        if !spelling.is_null() {
                            return cbm_rust_c_resolve_type_name(
                                &self.names,
                                spelling,
                            );
                        }
                    }
                    if kind == b"enum_specifier" {
                        cbm_type_builtin(arena, c_str(c"int"))
                    } else {
                        (self.anonymous_struct)(template.arena)
                    }
                }
                b"type_descriptor" | b"parenthesized_type" => {
                    let child = if kind == b"type_descriptor" {
                        node.named_children()
                            .find(|child| child.kind() != c"type_qualifier")
                    } else {
                        node.named_children().next()
                    };
                    match child {
                        Some(child) => self.parse(child),
                        None => cbm_type_unknown(),
                    }
                }
                b"dependent_type" | b"dependent_name" => {
                    let text = self.text(node);
                    if text.is_null() {
                        cbm_type_unknown()
                    } else {
                        cbm_type_named(
                            arena,
                            cbm_rust_c_build_qn(template.arena, text),
                        )
                    }
                }
                _ => {
                    let declarator = cbm_rust_c_parse_declarator_type(
                        arena,
                        *node.as_raw(),
                        template.native,
                        template.parse_argument,
                    );
                    if declarator.is_null() {
                        cbm_type_unknown()
                    } else {
                        declarator
                    }
                }
            }
        }
    }
}

/// The parser borrows live C resolver state and a node from its source tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_parse_type_node(
    parser: &TypeAstParser,
    node: RawNode,
) -> Type {
    // SAFETY: The caller lends the native tree and resolver context.
    unsafe {
        if node.is_null() {
            cbm_type_unknown()
        } else {
            parser.parse(BorrowedNode::from_root(&node))
        }
    }
}

/// The declaration and parser borrow the same live tree and source.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_parse_declaration_type(
    parser: &TypeAstParser,
    node: RawNode,
) -> Type {
    // SAFETY: The caller keeps the declaration and resolver state live.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let child = node.named_children().find(|child| {
            !matches!(
                child.kind().to_bytes(),
                b"init_declarator"
                    | b"identifier"
                    | b"pointer_declarator"
                    | b"reference_declarator"
                    | b"array_declarator"
                    | b"function_declarator"
                    | b"storage_class_specifier"
                    | b"type_qualifier"
                    | b"virtual"
                    | b"explicit"
                    | b"virtual_function_specifier"
                    | b"access_specifier"
                    | b"friend"
                    | b"comment"
            )
        });
        match child {
            Some(child) => parser.parse(child),
            None => cbm_type_unknown(),
        }
    }
}
