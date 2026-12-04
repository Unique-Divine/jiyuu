//! Type construction for C and C++ declarators.

use std::ffi::c_void;
use std::ptr::null;

use crate::ffi_output::written;
use crate::go_eval::native::{
    Type, cbm_type_func, cbm_type_pointer, cbm_type_slice, cbm_type_unknown,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::rust_rustdoc::cbm_type_reference;

/// C lends a live declarator and the context used to parse its first named
/// child. A null result tells the caller to continue dispatching the node.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_parse_declarator_type(
    arena: *mut c_void,
    node: RawNode,
    native: *mut c_void,
    parse_child: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
) -> Type {
    // SAFETY: The caller keeps the node, arena, and recursive parser alive.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let kind = node.kind().to_bytes();
        let constructor: unsafe extern "C" fn(*mut c_void, Type) -> Type =
            match kind {
                b"pointer_declarator" | b"pointer_type" => cbm_type_pointer,
                b"reference_declarator" | b"abstract_reference_declarator" => {
                    cbm_type_reference
                }
                b"array_declarator" | b"array_type" => cbm_type_slice,
                b"function_declarator" | b"abstract_function_declarator" => {
                    return cbm_type_func(arena, null(), null(), null());
                }
                _ => return null(),
            };
        let Some(child) = node.named_children().next() else {
            let unknown = cbm_type_unknown();
            // Only pointers and references wrap a missing child.
            return if matches!(kind, b"array_declarator" | b"array_type") {
                unknown
            } else {
                constructor(arena, unknown)
            };
        };
        written(child.as_raw(), 1);
        let element = parse_child(native, child.as_raw());
        constructor(arena, element)
    }
}
