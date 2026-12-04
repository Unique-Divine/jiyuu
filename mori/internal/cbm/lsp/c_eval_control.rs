//! Maintain depth and memo state around native C-family expression evaluation.

use std::ffi::{c_int, c_uint, c_void};

use crate::ffi_output::{write, written};
use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::RawNode;

#[repr(C)]
struct EvalControl {
    native: *mut c_void,
    depth: *mut c_int,
    truncations: *mut u32,
    failure: *mut c_uint,
    depth_limit: c_int,
    memo_failed: c_uint,
    depth_exceeded: c_uint,
    reset: unsafe extern "C" fn(*mut c_void),
    lookup: unsafe extern "C" fn(*const c_void, *const c_void) -> Type,
    insert: unsafe extern "C" fn(*mut c_void, *const c_void, Type) -> bool,
    chain: unsafe extern "C" fn(*mut c_void, RawNode),
    inner: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
}

impl EvalControl {
    // Callbacks may reenter evaluation, so do not hold references to native state.
    unsafe fn evaluate_node(&self, node: RawNode) -> Type {
        // SAFETY: C lends the evaluator state and the active syntax tree.
        unsafe {
            let before = self.truncations.read();
            write(self.depth, self.depth.read() + 1);
            written(&node, 1);
            let result = (self.inner)(self.native, &node);
            write(self.depth, self.depth.read() - 1);
            let result = if result.is_null() {
                cbm_type_unknown()
            } else {
                result
            };
            if self.failure.read() == 0
                && self.truncations.read() == before
                && !(self.insert)(self.native, node.identity(), result)
            {
                write(self.failure, self.memo_failed);
            }
            if self.failure.read() == 0 {
                result
            } else {
                cbm_type_unknown()
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_expr_node(
    eval: &EvalControl,
    node: RawNode,
) -> Type {
    // SAFETY: The native chain walker lends a node on a live tree.
    unsafe { eval.evaluate_node(node) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_expr(
    eval: &EvalControl,
    node: RawNode,
) -> Type {
    // SAFETY: C lends the live tree, evaluator state and its callbacks.
    unsafe {
        if eval.failure.read() != 0 || node.is_null() {
            return cbm_type_unknown();
        }
        let depth = eval.depth.read();
        if depth > eval.depth_limit {
            write(eval.truncations, eval.truncations.read().wrapping_add(1));
            write(eval.failure, eval.depth_exceeded);
            return cbm_type_unknown();
        }
        if depth == 0 {
            // Scope may have changed since the previous outer evaluation.
            (eval.reset)(eval.native);
        }
        let cached = (eval.lookup)(eval.native, node.identity());
        if !cached.is_null() {
            return cached;
        }
        (eval.chain)(eval.native, node);
        if eval.failure.read() != 0 {
            return cbm_type_unknown();
        }
        eval.evaluate_node(node)
    }
}
