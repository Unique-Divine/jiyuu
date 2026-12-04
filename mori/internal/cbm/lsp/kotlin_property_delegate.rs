//! Register the Kotlin access operators proven for a delegated property.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_expression_nodes::{
    cbm_kotlin_registered_func_qn, kotlin_lookup_method, kt_type_qn_of,
};
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};

unsafe extern "C" {
    fn cbm_kotlin_record_property_delegate(
        ctx: *mut KotlinContext,
        owner: *const c_char,
        name: *const c_char,
        getter: *const c_char,
        setter: *const c_char,
    );
}

fn is_class_property(mut node: BorrowedNode<'_>) -> bool {
    for _ in 0..12 {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind().to_bytes() {
            b"function_declaration"
            | b"lambda_literal"
            | b"anonymous_function" => return false,
            b"class_body" | b"enum_class_body" => return true,
            _ => node = parent,
        }
    }
    false
}

// The context owns the registry, and class and method names are live C strings.
unsafe fn method_qn(
    ctx: *mut KotlinContext,
    class: *const c_char,
    method: &CStr,
) -> *const c_char {
    // SAFETY: The caller keeps the context and names alive through lookup.
    unsafe {
        let found = kotlin_lookup_method(ctx, class, method.as_ptr());
        if found.is_null() {
            ptr::null()
        } else {
            cbm_kotlin_registered_func_qn(found)
        }
    }
}

/// # Safety
/// The property borrows the live context's tree. The context owns the
/// enclosing-class slot, and a non-null explicit owner is a live C string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_register_property_delegate(
    ctx: *mut KotlinContext,
    enclosing_class: *const *const c_char,
    explicit_owner: *const c_char,
    property: &RawNode,
) {
    // SAFETY: The caller keeps the property and its descendants alive.
    let property = unsafe { BorrowedNode::from_root(property) };
    let Some(delegate) = child_kind(property, c"property_delegate") else {
        return;
    };
    let Some(name) =
        child_kind(property, c"variable_declaration").and_then(name_child)
    else {
        return;
    };
    let Some(expression) =
        delegate.indexed_children().find(|child| child.is_named())
    else {
        return;
    };
    // SAFETY: All callbacks use the borrowed context, registry, and tree.
    unsafe {
        let name = cbm_kotlin_type_node_text(ctx, name.as_raw());
        if name.is_null() {
            return;
        }
        let ty = cbm_kotlin_eval_expression_type(ctx, expression.as_raw());
        let class = kt_type_qn_of(ty);
        if class.is_null() {
            return;
        }
        let getter = method_qn(ctx, class, c"getValue");
        let mutable = property
            .indexed_children()
            .find(|child| child.kind() == c"binding_pattern_kind")
            .is_some_and(|binding| {
                binding
                    .indexed_children()
                    .any(|child| child.kind() == c"var")
            });
        let setter = if mutable {
            method_qn(ctx, class, c"setValue")
        } else {
            ptr::null()
        };
        let owner = if !explicit_owner.is_null() {
            explicit_owner
        } else if is_class_property(property) {
            *enclosing_class
        } else {
            ptr::null()
        };
        cbm_kotlin_record_property_delegate(ctx, owner, name, getter, setter);
    }
}
