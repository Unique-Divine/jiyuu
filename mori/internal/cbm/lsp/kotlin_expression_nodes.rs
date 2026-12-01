//! Classify Kotlin operators, literals, and callable occurrences.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, TypeRegistry, cbm_registry_lookup_type,
};

unsafe extern "C" {
    pub(crate) fn cbm_scope_contains(
        scope: *const c_void,
        name: *const c_char,
    ) -> bool;
    pub(crate) fn cbm_scope_lookup(
        scope: *const c_void,
        name: *const c_char,
    ) -> Type;
    pub(crate) fn cbm_scope_lookup_callable(
        scope: *const c_void,
        name: *const c_char,
    ) -> *const c_char;
    pub(crate) fn kt_type_qn_of(ty: Type) -> *const c_char;
    pub(crate) fn cbm_kotlin_registered_func_qn(
        func: *const RegisteredFunc,
    ) -> *const c_char;
    fn kt_materialized_constructor_qn(
        ctx: *mut KotlinContext,
        class: *const c_char,
    ) -> *const c_char;
    pub(crate) fn kotlin_lookup_method(
        ctx: *mut KotlinContext,
        class: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
    pub(crate) fn kotlin_resolve_function_name(
        ctx: *mut KotlinContext,
        name: *const c_char,
    ) -> *const c_char;
}

fn direct_token(node: BorrowedNode<'_>, token: &CStr) -> bool {
    node.indexed_children()
        .any(|child| !child.is_named() && child.kind() == token)
}

/// # Safety
///
/// The caller lends a node from a live tree and a C token name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_direct_unnamed_token(
    node: &RawNode,
    token: *const c_char,
) -> bool {
    // SAFETY: The caller keeps the tree and token alive.
    unsafe { direct_token(BorrowedNode::from_root(node), CStr::from_ptr(token)) }
}

/// # Safety
///
/// The caller lends a non-null node from a live Kotlin tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_binary_operator_method(
    node: &RawNode,
) -> *const c_char {
    // SAFETY: The caller keeps the node and tree alive.
    let node = unsafe { BorrowedNode::from_root(node) };
    // Malformed nodes can contain more than one operator. Keep the C
    // resolver's token precedence when selecting a method.
    if direct_token(node, c"===") || direct_token(node, c"!==") {
        return ptr::null();
    }
    for (tokens, method) in [
        ([c"==", c"!="].as_slice(), c"equals"),
        (&[c"..<"], c"rangeUntil"),
        (&[c".."], c"rangeTo"),
        (&[c"<=", c">=", c"<", c">"], c"compareTo"),
        (&[c"+"], c"plus"),
        (&[c"-"], c"minus"),
        (&[c"*"], c"times"),
        (&[c"/"], c"div"),
        (&[c"%"], c"rem"),
    ] {
        if tokens.iter().any(|token| direct_token(node, token)) {
            return method.as_ptr();
        }
    }
    ptr::null()
}

/// # Safety
///
/// The caller lends a non-null node from a live Kotlin tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_unary_operator_method(
    node: &RawNode,
) -> *const c_char {
    // SAFETY: The caller keeps the node and tree alive.
    let node = unsafe { BorrowedNode::from_root(node) };
    for (token, method) in [(c"++", c"inc"), (c"--", c"dec")] {
        if direct_token(node, token) {
            return method.as_ptr();
        }
    }
    if node.kind() != c"postfix_expression" {
        for (token, method) in
            [(c"!", c"not"), (c"-", c"unaryMinus"), (c"+", c"unaryPlus")]
        {
            if direct_token(node, token) {
                return method.as_ptr();
            }
        }
    }
    ptr::null()
}

fn contains_node(outer: BorrowedNode<'_>, inner: BorrowedNode<'_>) -> bool {
    let outer = outer.range();
    let inner = inner.range();
    outer.start <= inner.start && outer.end >= inner.end
}

/// # Safety
///
/// The caller lends a non-null node from a live Kotlin tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_index_is_write_lhs(index: &RawNode) -> bool {
    // SAFETY: The caller keeps the node and tree alive.
    let index = unsafe { BorrowedNode::from_root(index) };
    let mut ancestor = index.parent();
    while let Some(parent) = ancestor {
        match parent.kind().to_bytes() {
            b"assignment" => {
                return parent
                    .field(c"left")
                    .or_else(|| parent.named_children().next())
                    .is_some_and(|lhs| contains_node(lhs, index));
            }
            b"prefix_expression"
            | b"postfix_expression"
            | b"unary_expression"
                if direct_token(parent, c"++")
                    || direct_token(parent, c"--") =>
            {
                return contains_node(parent, index);
            }
            b"parenthesized_expression"
            | b"directly_assignable_expression"
            | b"assignable_expression"
            | b"parenthesized_directly_assignable_expression"
            | b"expression" => ancestor = parent.parent(),
            _ => break,
        }
    }
    false
}

fn literal_name(node: BorrowedNode<'_>, source: &[u8]) -> Option<&'static CStr> {
    let text = || {
        node.text(source)
            .and_then(|bytes| bytes.split(|&byte| byte == 0).next())
            .unwrap_or_default()
    };
    Some(match node.kind().to_bytes() {
        b"string_literal" | b"multiline_string_literal" => c"kotlin.String",
        b"character_literal" => c"kotlin.Char",
        b"number_literal" => {
            let text = text();
            match text.last() {
                Some(b'l' | b'L') => c"kotlin.Long",
                Some(b'f' | b'F') => c"kotlin.Float",
                _ if text
                    .iter()
                    .any(|&byte| matches!(byte, b'.' | b'e' | b'E')) =>
                {
                    c"kotlin.Double"
                }
                _ => c"kotlin.Int",
            }
        }
        b"float_literal" => c"kotlin.Double",
        b"boolean_literal" => c"kotlin.Boolean",
        b"null_literal" => c"kotlin.Nothing",
        _ if text() == b"null" => c"kotlin.Nothing",
        _ => return None,
    })
}

/// # Safety
///
/// The caller lends a non-null node from a live Kotlin tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_callable_reference_has_ambiguous_parent(
    node: &RawNode,
) -> bool {
    // SAFETY: Every ancestor is borrowed from the same live tree.
    let mut node = unsafe { BorrowedNode::from_root(node) };
    for _ in 0..8 {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind().to_bytes() {
            b"if_expression"
            | b"when_expression"
            | b"elvis_expression"
            | b"binary_expression"
            | b"additive_expression"
            | b"multiplicative_expression" => {
                return true;
            }
            b"property_declaration"
            | b"value_argument"
            | b"call_expression"
            | b"return_expression" => return false,
            _ => node = parent,
        }
    }
    false
}

/// # Safety
///
/// The caller lends a non-null node from a live Kotlin tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_identifier_is_value_occurrence(
    node: &RawNode,
) -> bool {
    // SAFETY: The caller keeps the node and its ancestors live.
    let node = unsafe { BorrowedNode::from_root(node) };
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind().to_bytes() {
        b"variable_declaration"
        | b"parameter"
        | b"class_parameter"
        | b"function_declaration"
        | b"class_declaration"
        | b"object_declaration"
        | b"import"
        | b"import_header"
        | b"package_header"
        | b"user_type"
        | b"callable_reference"
        | b"function_body" => false,
        b"navigation_expression" => parent
            .indexed_children()
            .find(|child| child.is_named())
            .is_some_and(|child| child.same_as(node)),
        b"call_expression" => parent
            .indexed_children()
            .find(|child| child.is_named())
            .is_none_or(|child| !child.same_as(node)),
        _ => true,
    }
}

/// # Safety
///
/// The caller lends a non-null node from a live Kotlin tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_identifier_is_direct_argument(
    node: &RawNode,
) -> bool {
    // SAFETY: The caller keeps the node and its ancestors live.
    let mut node = unsafe { BorrowedNode::from_root(node) };
    for _ in 0..5 {
        let Some(parent) = node.parent() else {
            return false;
        };
        let is_only_child = || {
            parent.named_child_count() == 1
                && parent
                    .named_children()
                    .next()
                    .is_some_and(|child| child.same_as(node))
        };
        match parent.kind().to_bytes() {
            b"value_argument" => return is_only_child(),
            b"value_arguments" => return true,
            b"expression"
            | b"primary_expression"
            | b"parenthesized_expression"
            | b"annotated_expression"
                if is_only_child() =>
            {
                node = parent
            }
            _ => return false,
        }
    }
    false
}

/// # Safety
///
/// The caller lends the live Kotlin context and its scope and registry.
/// A non-null node belongs to the tree parsed from the context's source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_exact_callable_reference_target(
    ctx: *mut KotlinContext,
    scope: *const c_void,
    registry: *const TypeRegistry,
    node: &RawNode,
) -> *const c_char {
    if ctx.is_null() || node.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller keeps the node and its tree live.
    let mut node = unsafe { BorrowedNode::from_root(node) };
    while matches!(
        node.kind().to_bytes(),
        b"expression"
            | b"primary_expression"
            | b"parenthesized_expression"
            | b"annotated_expression"
    ) {
        if node.named_child_count() != 1 {
            return ptr::null();
        }
        let Some(child) = node.named_children().next() else {
            return ptr::null();
        };
        node = child;
    }
    // SAFETY: Every string and type below belongs to the borrowed context
    // or registry. The live node shares the context's source.
    unsafe {
        if node.kind() != c"callable_reference"
            || cbm_kotlin_callable_reference_has_ambiguous_parent(node.as_raw())
        {
            return ptr::null();
        }
        let count = node.named_child_count();
        if !(1..=2).contains(&count) {
            return ptr::null();
        }
        let Some(member) = node.named_children().last() else {
            return ptr::null();
        };
        let member = cbm_kotlin_type_node_text(ctx, member.as_raw());
        if member.is_null() {
            return ptr::null();
        }
        if count == 2 {
            let Some(receiver) = node.named_children().next() else {
                return ptr::null();
            };
            let receiver = cbm_kotlin_type_node_text(ctx, receiver.as_raw());
            if receiver.is_null() || *receiver == 0 {
                return ptr::null();
            }
            let class = if cbm_scope_contains(scope, receiver) {
                kt_type_qn_of(cbm_scope_lookup(scope, receiver))
            } else {
                let candidate = kotlin_resolve_class_name(ctx, receiver);
                if cbm_registry_lookup_type(registry, candidate).is_null() {
                    return ptr::null();
                }
                candidate
            };
            if class.is_null() {
                return ptr::null();
            }
            let target = kotlin_lookup_method(ctx, class, member);
            if target.is_null() {
                return ptr::null();
            }
            return cbm_kotlin_registered_func_qn(target);
        }
        if cbm_scope_contains(scope, member) {
            return cbm_scope_lookup_callable(scope, member);
        }
        let class = kotlin_resolve_class_name(ctx, member);
        if !cbm_registry_lookup_type(registry, class).is_null() {
            return kt_materialized_constructor_qn(ctx, class);
        }
        kotlin_resolve_function_name(ctx, member)
    }
}

/// # Safety
///
/// The caller lends a live arena and a node in the supplied source. A
/// non-null source points to at least the given number of readable bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_eval_literal_type(
    arena: *mut c_void,
    source: *const u8,
    len: c_int,
    node: &RawNode,
) -> Type {
    // SAFETY: The caller owns the live tree and the correct source buffer.
    let node = unsafe { BorrowedNode::from_root(node) };
    let source = if source.is_null() || len <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(source, len as usize) }
    };
    match literal_name(node, source) {
        Some(name) => unsafe { cbm_type_named(arena, name.as_ptr()) },
        None => unsafe { cbm_type_unknown() },
    }
}
