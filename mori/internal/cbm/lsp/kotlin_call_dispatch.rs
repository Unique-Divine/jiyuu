//! Select Kotlin call and navigation nodes for resolution.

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
        let Some(callee) = BorrowedNode::from_root(call)
            .indexed_children()
            .find(|child| child.is_named())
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
