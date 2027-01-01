//! Select Kotlin call and navigation nodes for resolution.

use std::ffi::c_void;
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_eval_expression_type};
use crate::native_tree::{BorrowedNode, RawNode};

unsafe extern "C" {
    fn cbm_kotlin_eval_identifier_call(
        ctx: *mut KotlinContext,
        call: &RawNode,
        callee: &RawNode,
    ) -> Type;
    fn cbm_kotlin_eval_navigation_call(
        ctx: *mut KotlinContext,
        call: &RawNode,
        callee: &RawNode,
    ) -> Type;
    fn cbm_kotlin_typed_call(ctx: *const KotlinContext) -> *const c_void;
    fn cbm_kotlin_swap_typed_call(
        ctx: *mut KotlinContext,
        call: *const c_void,
    ) -> *const c_void;
}

/// A call with its type. In a chain such as `a.b { }.c { }`, each call is typed from the one
/// before, and not from the start of the chain.
pub(crate) struct TypedCall<'tree> {
    pub(crate) call: BorrowedNode<'tree>,
    pub(crate) ty: Type,
}

/// Runs `evaluate` while the type of this call is known.
///
/// # Safety
/// The call belongs to the tree of the live context.
pub(crate) unsafe fn with_typed_call<T>(
    ctx: *mut KotlinContext,
    call: Option<&TypedCall<'_>>,
    evaluate: impl FnOnce() -> T,
) -> T {
    let call = call.map_or(ptr::null(), ptr::from_ref);
    // SAFETY: The context holds the call only while `evaluate` runs.
    unsafe {
        let around = cbm_kotlin_swap_typed_call(ctx, call.cast());
        let result = evaluate();
        cbm_kotlin_swap_typed_call(ctx, around);
        result
    }
}

/// # Safety
/// The call node comes from a live Kotlin tree and the context is initialized.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_eval_call_expression(
    ctx: *mut KotlinContext,
    call: &RawNode,
) -> Type {
    // SAFETY: The tree and context remain live across the callbacks.
    unsafe {
        let node = BorrowedNode::from_root(call);
        if let Some(typed) =
            cbm_kotlin_typed_call(ctx).cast::<TypedCall<'_>>().as_ref()
            && typed.call.same_as(node)
        {
            return typed.ty;
        }
        let Some(callee) =
            node.indexed_children().find(|child| child.is_named())
        else {
            return cbm_type_unknown();
        };
        match callee.kind().to_bytes() {
            b"identifier" | b"simple_identifier" => {
                cbm_kotlin_eval_identifier_call(ctx, call, callee.as_raw())
            }
            b"navigation_expression" => {
                cbm_kotlin_eval_navigation_call(ctx, call, callee.as_raw())
            }
            _ => cbm_kotlin_eval_expression_type(ctx, callee.as_raw()),
        }
    }
}

/// # Safety
/// The input node comes from a live tree and the output slot is writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_select_navigation_member(
    nav: &RawNode,
    out: *mut RawNode,
) {
    // SAFETY: The caller lends the tree and output slot.
    unsafe {
        let selector = navigation_member(BorrowedNode::from_root(nav));
        ffi_output::write(
            out,
            selector.map_or(RawNode::NULL, |node| *node.as_raw()),
        );
    }
}

pub(crate) fn navigation_member(
    nav: BorrowedNode<'_>,
) -> Option<BorrowedNode<'_>> {
    let last = nav.indexed_children().rfind(|child| child.is_named())?;
    if last.kind() == c"navigation_suffix" {
        Some(
            last.indexed_children()
                .find(|child| child.kind() == c"simple_identifier")
                .unwrap_or(last),
        )
    } else {
        Some(last)
    }
}
