//! Resolve Kotlin calls and select the receiver for a trailing lambda.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_named};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_expression_nodes::{
    kotlin_lookup_method, kotlin_resolve_function_name, kt_type_qn_of,
};
use crate::kotlin_inheritance::cbm_kotlin_inheritance;
use crate::kotlin_inherited_properties::bind_parents;
use crate::kotlin_lambda::cbm_kotlin_process_lambda;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_registry_lookup_func,
};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_kotlin_resolve_outer_call(ctx: *mut KotlinContext, call: &RawNode);
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
    fn cbm_kotlin_navigation_member_text(
        ctx: *mut KotlinContext,
        navigation: &RawNode,
    ) -> *mut c_char;
    fn cbm_kotlin_registered_func_decorators(
        function: *const RegisteredFunc,
    ) -> *const *const c_char;
}

/// How many arguments a call passes, a trailing lambda included.
pub(crate) fn argument_count(call: BorrowedNode<'_>) -> Option<c_int> {
    if call.kind() != c"call_expression" {
        return None;
    }
    let suffix = child_kind(call, c"call_suffix").unwrap_or(call);
    let listed = child_kind(suffix, c"value_arguments").map_or(0, |list| {
        list.named_children()
            .filter(|child| child.kind() == c"value_argument")
            .count()
    });
    let lambda = usize::from(trailing_lambda(call).is_some());
    c_int::try_from(listed + lambda).ok()
}

fn trailing_lambda(call: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    call.indexed_children().find_map(|mut node| {
        if node.kind() == c"call_suffix" {
            node = child_kind(node, c"annotated_lambda")
                .or_else(|| child_kind(node, c"lambda_literal"))?;
        }
        match node.kind().to_bytes() {
            b"annotated_lambda" => {
                Some(child_kind(node, c"lambda_literal").unwrap_or(node))
            }
            b"lambda_literal" => Some(node),
            _ => None,
        }
    })
}

// The function and the null-terminated decorator list belong to the live registry.
unsafe fn decorator_receiver(
    arena: *mut Arena,
    function: *const RegisteredFunc,
) -> Type {
    const PREFIX: &[u8] = b"lambda_receiver:";
    if function.is_null() {
        return ptr::null();
    }
    // SAFETY: Decorators and strings are registry-owned; the result uses the live arena.
    unsafe {
        let mut decorators = cbm_kotlin_registered_func_decorators(function);
        if !decorators.is_null() {
            loop {
                let value = *decorators;
                if value.is_null() {
                    break;
                }
                if CStr::from_ptr(value).to_bytes().starts_with(PREFIX) {
                    return cbm_type_named(
                        arena.cast(),
                        value.add(PREFIX.len()),
                    );
                }
                decorators = decorators.add(1);
            }
        }
        ptr::null()
    }
}

// The callee borrows the context's tree. The registry and arena stay live.
unsafe fn receiver_type(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    callee: BorrowedNode<'_>,
) -> Type {
    // SAFETY: All nodes, names, and types borrow the live context or the registry.
    unsafe {
        match callee.kind().to_bytes() {
            b"navigation_expression" => {
                let Some(receiver) = callee.named_children().next() else {
                    return ptr::null();
                };
                let outer =
                    cbm_kotlin_eval_expression_type(ctx, receiver.as_raw());
                let class = kt_type_qn_of(outer);
                if !class.is_null() {
                    let member =
                        cbm_kotlin_navigation_member_text(ctx, callee.as_raw());
                    if !member.is_null() {
                        let hint = decorator_receiver(
                            arena,
                            kotlin_lookup_method(ctx, class, member),
                        );
                        if !hint.is_null() {
                            return hint;
                        }
                    }
                }
                outer
            }
            b"identifier" | b"simple_identifier" => {
                let name = cbm_kotlin_type_node_text(ctx, callee.as_raw());
                if name.is_null() {
                    return ptr::null();
                }
                let qn = kotlin_resolve_function_name(ctx, name);
                if qn.is_null() || registry.is_null() {
                    return ptr::null();
                }
                decorator_receiver(arena, cbm_registry_lookup_func(registry, qn))
            }
            _ => ptr::null(),
        }
    }
}

/// # Safety
/// The caller lends a node from its live tree and the context, arena,
/// registry, and scope and receiver slots used by resolver callbacks.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_call_with_lambda(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    it_type: *mut Type,
    this_type: *mut Type,
    call: &RawNode,
) {
    // SAFETY: The call and its descendants borrow the caller's live tree.
    let call = unsafe { BorrowedNode::from_root(call) };
    // SAFETY: The callbacks borrow the live tree and context.
    unsafe {
        cbm_kotlin_resolve_outer_call(ctx, call.as_raw());
        for child in call
            .indexed_children()
            .filter(|child| child.is_named())
            .skip(1)
        {
            cbm_kotlin_resolve_call_child(ctx, child.as_raw());
        }
        if let Some(lambda) = trailing_lambda(call)
            && let Some(callee) =
                call.indexed_children().find(|child| child.is_named())
        {
            let receiver = receiver_type(ctx, arena, registry, callee);
            // The grammar reads the body of `object : Base() { .. }` as a lambda.
            let outer = *scope;
            if callee.kind() == c"object_literal" {
                *scope = cbm_scope_push(arena, outer);
                let owner = if (*this_type).is_null() {
                    ptr::null()
                } else {
                    kt_type_qn_of(*this_type)
                };
                let parents =
                    cbm_kotlin_inheritance(ctx, arena, callee.as_raw(), true);
                bind_parents(
                    ctx,
                    arena,
                    registry,
                    *scope,
                    owner,
                    parents.cast_const(),
                );
            }
            cbm_kotlin_process_lambda(
                ctx,
                arena,
                scope,
                it_type,
                this_type,
                receiver,
                lambda.as_raw(),
            );
            *scope = outer;
        }
    }
}
