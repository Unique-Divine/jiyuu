//! Read namespace and use declarations for the PHP LSP context.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::php_names::{
    cbm_arena_sprintf, cbm_php_scope_view, cbm_php_short_name, dotted,
};
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_use_table::php_lsp_add_use;

// Matches the use-kind constants in php_lsp.h.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
enum UseKind {
    Class,
    Function,
    Const,
}

unsafe extern "C" {
    fn cbm_php_set_namespace(ctx: *mut PhpContext, name: *const c_char);
    fn cbm_php_set_normalized_namespace(
        ctx: *mut PhpContext,
        name: *const c_char,
    );
    fn cbm_php_store_use(
        ctx: *mut PhpContext,
        name: &RawNode,
        alias: *const RawNode,
        prefix: *const c_char,
        kind: UseKind,
    );
}

/// # Safety
/// The live file context owns the namespace string. A non-null source name
/// is terminated and lives through the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_set_namespace_rust(
    ctx: *mut PhpContext,
    name: *const c_char,
) {
    let normalized: *const c_char = if name.is_null() {
        ptr::null()
    } else {
        let view = unsafe { cbm_php_scope_view(ctx) };
        unsafe { dotted(view.arena, CStr::from_ptr(name).to_bytes()) }
    };
    unsafe { cbm_php_set_normalized_namespace(ctx, normalized) };
}

/// # Safety
/// The file context, target and optional alias borrow the same live parsed
/// source. A non-null prefix lives through the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_php_store_use_rust(
    ctx: *mut PhpContext,
    target: &RawNode,
    alias: *const RawNode,
    prefix: *const c_char,
    kind: UseKind,
) {
    let mut full = unsafe { cbm_php_node_text(ctx, target) };
    if full.is_null() {
        return;
    }
    let arena = unsafe { cbm_php_scope_view(ctx) }.arena;
    if !prefix.is_null() && unsafe { *prefix } != 0 {
        full = unsafe {
            cbm_arena_sprintf(arena, c"%s\\%s".as_ptr(), prefix, full)
        };
        if full.is_null() {
            return;
        }
    }
    let target = unsafe { dotted(arena, CStr::from_ptr(full).to_bytes()) };
    let alias = unsafe { alias.as_ref() }.map_or(ptr::null(), |alias| unsafe {
        cbm_php_node_text(ctx, alias)
    });
    let local = if alias.is_null() {
        unsafe { cbm_php_short_name(target) }
    } else {
        alias
    };
    unsafe { php_lsp_add_use(ctx, local, target, kind as i32) };
}

fn use_kind(node: Node<'_>, fallback: UseKind) -> UseKind {
    node.unnamed_children()
        .find_map(|child| match child.kind().to_bytes() {
            b"function" => Some(UseKind::Function),
            b"const" => Some(UseKind::Const),
            _ => None,
        })
        .unwrap_or(fallback)
}

fn collect_use_clause(
    ctx: *mut PhpContext,
    clause: Node<'_>,
    kind: UseKind,
    prefix: *const c_char,
) {
    let mut target = None;
    let mut alias = None;
    let mut names = 0;
    for child in clause.named_children() {
        match child.kind().to_bytes() {
            b"qualified_name" | b"name" => {
                if names == 0 {
                    target = Some(child);
                } else if names == 1 && alias.is_none() {
                    alias = Some(child);
                }
                names += 1;
            }
            b"namespace_aliasing_clause" => {
                if let Some(explicit_alias) =
                    child.named_children().find(|node| node.kind() == c"name")
                {
                    alias = Some(explicit_alias);
                }
            }
            _ => {}
        }
    }
    if let Some(target) = target {
        let alias = alias.as_ref().map_or(ptr::null(), |node| node.as_raw());
        // SAFETY: The context, nodes, and any prefix are borrowed for this
        // synchronous call. C stores its own arena copies.
        unsafe { cbm_php_store_use(ctx, target.as_raw(), alias, prefix, kind) };
    }
}

fn collect_use_declaration(ctx: *mut PhpContext, declaration: Node<'_>) {
    let kind = use_kind(declaration, UseKind::Class);
    let mut prefix = ptr::null();
    for child in declaration.named_children() {
        match child.kind().to_bytes() {
            b"namespace_use_clause" => {
                collect_use_clause(ctx, child, kind, ptr::null());
            }
            b"namespace_name" | b"qualified_name" | b"name" => {
                // SAFETY: The node and its source are live for the native call.
                prefix = unsafe { cbm_php_node_text(ctx, child.as_raw()) };
            }
            b"namespace_use_group" => {
                for clause in child.named_children().filter(|node| {
                    matches!(
                        node.kind().to_bytes(),
                        b"namespace_use_clause" | b"namespace_use_group_clause"
                    )
                }) {
                    let clause_kind = if kind == UseKind::Class {
                        use_kind(clause, kind)
                    } else {
                        kind
                    };
                    collect_use_clause(ctx, clause, clause_kind, prefix);
                }
            }
            _ => {}
        }
    }
}

/// # Safety
///
/// C supplies a live PHP context and source. The declaration is null or
/// belongs to the tree parsed from that source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_collect_declaration(
    ctx: *mut PhpContext,
    declaration: &RawNode,
) {
    if declaration.is_null() {
        return;
    }
    let declaration = unsafe { Node::from_root(declaration) };
    match declaration.kind().to_bytes() {
        b"namespace_use_declaration" => {
            collect_use_declaration(ctx, declaration)
        }
        b"namespace_definition" => {
            for child in declaration
                .named_children()
                .filter(|node| node.kind() == c"namespace_name")
            {
                let name = unsafe { cbm_php_node_text(ctx, child.as_raw()) };
                if !name.is_null() {
                    unsafe { cbm_php_set_namespace(ctx, name) };
                    break;
                }
            }
        }
        _ => {}
    }
}
