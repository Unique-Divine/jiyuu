//! Set PHP class and function scope while the resolver visits their bodies.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_builtin, cbm_type_unknown};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::Arena;
use crate::php_body_walk::cbm_php_visit_file_statement;
use crate::php_doc_comments::{
    cbm_php_bind_doc_tags, cbm_php_fetch_leading_doc,
};
use crate::php_names::{
    cbm_arena_sprintf, cbm_php_scope_view, php_resolve_class_name,
};
use crate::php_resolver::native::{PhpContext, cbm_php_node_text};
use crate::php_type_node::cbm_php_parse_type_node;

unsafe extern "C" {
    pub(super) fn cbm_scope_push(
        arena: *mut Arena,
        parent: *mut c_void,
    ) -> *mut c_void;
    fn cbm_scope_lookup(scope: *const c_void, name: *const c_char) -> Type;
    pub(super) fn cbm_scope_bind(
        scope: *mut c_void,
        name: *const c_char,
        ty: Type,
    );
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    fn cbm_php_set_function_scope(
        ctx: *mut PhpContext,
        scope: *mut c_void,
        qn: *const c_char,
    );
    fn cbm_php_set_class_scope(
        ctx: *mut PhpContext,
        class: *const c_char,
        parent: *const c_char,
    );
}

/// # Safety
/// The arena and any non-null names are borrowed from the current file.
unsafe fn qualified_name(
    arena: *mut Arena,
    prefix: *const c_char,
    name: *const c_char,
) -> *const c_char {
    unsafe {
        if prefix.is_null() {
            cbm_arena_strndup(
                arena.cast(),
                name,
                CStr::from_ptr(name).count_bytes(),
            )
        } else {
            cbm_arena_sprintf(arena, c"%s.%s".as_ptr(), prefix, name)
        }
    }
}

/// # Safety
/// The node borrows the source tree for the live PHP context.
pub(crate) unsafe fn variable_name(
    ctx: *mut PhpContext,
    node: Node<'_>,
) -> *const c_char {
    let name = unsafe { cbm_php_node_text(ctx, node.as_raw()) };
    if !name.is_null() && unsafe { *name } == b'$' as c_char {
        unsafe { name.add(1) }
    } else {
        name
    }
}

fn bind_parameters(
    ctx: *mut PhpContext,
    arena: *mut Arena,
    scope: *mut c_void,
    params: Node<'_>,
) {
    for param in params.named_children() {
        let kind = param.kind();
        if !matches!(
            kind.to_bytes(),
            b"simple_parameter"
                | b"variadic_parameter"
                | b"property_promotion_parameter"
        ) {
            continue;
        }
        let ty = if let Some(node) = param.field(c"type") {
            unsafe { cbm_php_parse_type_node(ctx, arena.cast(), node.as_raw()) }
        } else {
            unsafe { cbm_type_unknown() }
        };
        let name = param.field(c"name").or_else(|| {
            param
                .children()
                .find(|node| node.kind() == c"variable_name")
        });
        if let Some(name) = name {
            let name = unsafe { variable_name(ctx, name) };
            if !name.is_null() {
                let ty = if kind == c"variadic_parameter" {
                    unsafe { cbm_type_builtin(arena.cast(), c"array".as_ptr()) }
                } else {
                    ty
                };
                unsafe { cbm_scope_bind(scope, name, ty) };
            }
        }
    }
}

fn bind_captures(
    ctx: *mut PhpContext,
    scope: *mut c_void,
    outer: *mut c_void,
    node: Node<'_>,
) {
    for clause in node
        .named_children()
        .filter(|child| child.kind() == c"anonymous_function_use_clause")
    {
        for child in clause
            .named_children()
            .filter(|child| child.kind() == c"variable_name")
        {
            let name = unsafe { variable_name(ctx, child) };
            if name.is_null() {
                continue;
            }
            let ty = unsafe { cbm_scope_lookup(outer, name) };
            if !ty.is_null() {
                unsafe { cbm_scope_bind(scope, name, ty) };
            }
        }
    }
}

fn visit_function(ctx: *mut PhpContext, node: Node<'_>) {
    let kind = node.kind();
    let method = kind == c"method_declaration";
    let named = method
        || matches!(
            kind.to_bytes(),
            b"function_definition" | b"function_static_declaration"
        );
    let saved = unsafe { cbm_php_scope_view(ctx) };
    let scope = unsafe { cbm_scope_push(saved.arena, saved.scope) };
    unsafe { cbm_php_set_function_scope(ctx, scope, saved.enclosing_function) };
    if named && let Some(name) = node.field(c"name") {
        let name = unsafe { cbm_php_node_text(ctx, name.as_raw()) };
        if !name.is_null() {
            let prefix = if method && !saved.enclosing_class.is_null() {
                saved.enclosing_class
            } else {
                saved.module
            };
            let qn = unsafe { qualified_name(saved.arena, prefix, name) };
            unsafe { cbm_php_set_function_scope(ctx, scope, qn) };
        }
    }
    if let Some(params) = node.field(c"parameters") {
        bind_parameters(ctx, saved.arena, scope, params);
    }
    if kind == c"anonymous_function" {
        bind_captures(ctx, scope, saved.scope, node);
    }
    if named {
        let doc = unsafe {
            cbm_php_fetch_leading_doc(ctx, saved.arena, node.as_raw())
        };
        if !doc.is_null() && !scope.is_null() {
            unsafe { cbm_php_bind_doc_tags(ctx, saved.arena, doc, true) };
        }
    }
    if let Some(body) = node.field(c"body") {
        unsafe { cbm_php_visit_file_statement(ctx, body.as_raw()) };
    } else {
        for child in node.children() {
            unsafe { cbm_php_visit_file_statement(ctx, child.as_raw()) };
        }
    }
    unsafe {
        cbm_php_set_function_scope(ctx, saved.scope, saved.enclosing_function)
    };
}

fn resolve_parent(ctx: *mut PhpContext, node: Node<'_>) -> *const c_char {
    for clause in node
        .named_children()
        .filter(|child| child.kind() == c"base_clause")
    {
        for child in clause.named_children().filter(|child| {
            matches!(child.kind().to_bytes(), b"name" | b"qualified_name")
        }) {
            let name = unsafe { cbm_php_node_text(ctx, child.as_raw()) };
            if !name.is_null() {
                return unsafe { php_resolve_class_name(ctx, name) };
            }
        }
    }
    ptr::null()
}

/// # Safety
/// C lends a live PHP LSP context and a node parsed from its source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_process_function_scope(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    if !node.is_null() {
        visit_function(ctx, unsafe { Node::from_root(node) });
    }
}

/// # Safety
/// C lends a live PHP LSP context and a node parsed from its source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_php_process_class_scope(
    ctx: *mut PhpContext,
    node: &RawNode,
) {
    if node.is_null() {
        return;
    }
    let node = unsafe { Node::from_root(node) };
    let Some(name) = node.field(c"name") else {
        return;
    };
    let name = unsafe { cbm_php_node_text(ctx, name.as_raw()) };
    if name.is_null() {
        return;
    }
    let saved = unsafe { cbm_php_scope_view(ctx) };
    let class = unsafe { qualified_name(saved.arena, saved.module, name) };
    unsafe { cbm_php_set_class_scope(ctx, class, saved.parent_class) };
    let parent = resolve_parent(ctx, node);
    unsafe { cbm_php_set_class_scope(ctx, class, parent) };
    let body = node.field(c"body").or_else(|| {
        node.children()
            .find(|child| child.kind() == c"declaration_list")
    });
    if let Some(body) = body {
        for method in body
            .children()
            .filter(|child| child.kind() == c"method_declaration")
        {
            visit_function(ctx, method);
        }
    }
    unsafe {
        cbm_php_set_class_scope(ctx, saved.enclosing_class, saved.parent_class)
    };
}
