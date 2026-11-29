//! Walk top-level PHP declarations in the order used by the LSP.

use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::php_declarations::cbm_php_collect_declaration;
use crate::php_resolver::native::PhpContext;

unsafe extern "C" {
    fn cbm_php_visit_file_class(ctx: *mut PhpContext, node: &RawNode);
    fn cbm_php_visit_file_function(ctx: *mut PhpContext, node: &RawNode);
    pub(crate) fn cbm_php_visit_file_statement(
        ctx: *mut PhpContext,
        node: &RawNode,
    );
}

fn collect_declarations(ctx: *mut PhpContext, root: Node<'_>) {
    for node in root.children() {
        if matches!(
            node.kind().to_bytes(),
            b"namespace_definition" | b"namespace_use_declaration"
        ) {
            unsafe { cbm_php_collect_declaration(ctx, node.as_raw()) };
        }
    }
}

fn visit_declaration(ctx: *mut PhpContext, node: Node<'_>) {
    match node.kind().to_bytes() {
        b"class_declaration"
        | b"trait_declaration"
        | b"interface_declaration"
        | b"enum_declaration" => {
            unsafe { cbm_php_visit_file_class(ctx, node.as_raw()) };
        }
        b"function_definition" => {
            unsafe { cbm_php_visit_file_function(ctx, node.as_raw()) };
        }
        _ => {}
    }
}

fn visit_script_node(ctx: *mut PhpContext, node: Node<'_>) {
    match node.kind().to_bytes() {
        b"expression_statement" | b"echo_statement" | b"if_statement" => {
            unsafe { cbm_php_visit_file_statement(ctx, node.as_raw()) };
        }
        _ => visit_declaration(ctx, node),
    }
}

fn visit_namespace(ctx: *mut PhpContext, namespace: Node<'_>) {
    unsafe { cbm_php_collect_declaration(ctx, namespace.as_raw()) };
    for child in namespace.named_children() {
        match child.kind().to_bytes() {
            b"namespace_use_declaration" => {
                unsafe { cbm_php_collect_declaration(ctx, child.as_raw()) };
            }
            b"declaration_list" => {
                for node in child
                    .named_children()
                    .filter(|node| node.kind() == c"namespace_use_declaration")
                {
                    unsafe { cbm_php_collect_declaration(ctx, node.as_raw()) };
                }
            }
            _ => {}
        }
    }
    for child in namespace.named_children() {
        if matches!(
            child.kind().to_bytes(),
            b"declaration_list" | b"compound_statement"
        ) {
            for node in child.named_children() {
                visit_script_node(ctx, node);
            }
        } else {
            visit_declaration(ctx, child);
        }
    }
}

/// # Safety
/// The context and the tree parsed from its source are live for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_collect_file_declarations(
    ctx: *mut PhpContext,
    root: &RawNode,
) {
    if !root.is_null() {
        collect_declarations(ctx, unsafe { Node::from_root(root) });
    }
}

/// # Safety
/// The context and the tree parsed from its source are live for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_process_file(ctx: *mut PhpContext, root: &RawNode) {
    if root.is_null() {
        return;
    }
    let root = unsafe { Node::from_root(root) };
    collect_declarations(ctx, root);
    for node in root.children() {
        match node.kind().to_bytes() {
            b"namespace_definition" => visit_namespace(ctx, node),
            b"function_static_declaration" => {
                unsafe { cbm_php_visit_file_function(ctx, node.as_raw()) };
            }
            _ => visit_script_node(ctx, node),
        }
    }
}
