//! Evaluate pending operands of left-deep C and C++ expressions.

use std::ffi::{c_char, c_int, c_void};

use crate::c_chain_operand::operand;
use crate::c_chain_stack::cbm_rust_c_eval_chain_push;
use crate::ffi_output::written;
use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::Arena;

#[repr(C)]
struct ChainWalk {
    context: *mut c_void,
    arena: *mut Arena,
    source: *const c_char,
    source_len: u32,
    nodes: *mut *mut RawNode,
    len: *mut c_int,
    capacity: *mut c_int,
    lookup: unsafe extern "C" fn(*const c_void, *const c_void) -> Type,
    evaluate: unsafe extern "C" fn(*mut c_void, *const RawNode) -> bool,
}

/// C lends a live tree, its source, and the state of a healthy evaluator.
/// The evaluation callback can reenter the walk and grow the pending stack.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_chain_operands(
    walk: &ChainWalk,
    node: RawNode,
) {
    // SAFETY: The view lives separately from the callback's context. No
    // references to mutable stack state survive a callback into the evaluator.
    unsafe {
        let base = *walk.len;
        let mut current = BorrowedNode::from_root(&node);
        while let Some(next) = operand(current, walk.source, walk.source_len) {
            let link = *next.as_raw();
            if !(walk.lookup)(walk.context, link.identity()).is_null()
                || !cbm_rust_c_eval_chain_push(
                    walk.arena,
                    &mut *walk.nodes,
                    &mut *walk.len,
                    &mut *walk.capacity,
                    link,
                )
            {
                break;
            }
            current = next;
        }

        let mut index = *walk.len;
        while index > base {
            index -= 1;
            // Nested evaluation can replace the buffer. Reload it each time.
            let link = (*walk.nodes).add(index as usize).read();
            *walk.len = index;
            if (walk.lookup)(walk.context, link.identity()).is_null() {
                written(&link, 1);
                if !(walk.evaluate)(walk.context, &link) {
                    break;
                }
            }
        }
        *walk.len = base;
    }
}
