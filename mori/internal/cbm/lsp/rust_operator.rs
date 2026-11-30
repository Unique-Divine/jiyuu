//! Resolve Rust operator calls through the receiver's method registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::ffi_output;
use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::TypeRegistry;
use crate::rust_builtins::is_primitive;
use crate::rust_call_output::{cbm_rust_map_source_range, emit_operator};
use crate::rust_dispatch::cbm_rust_resolve_trait_method;
use crate::rust_statement::{
    NAMED, REFERENCE, cbm_rust_statement_function_qn, cbm_rust_type_view,
};

type Name = *const c_char;
const POINTER: u32 = 2;

/// # Safety
/// The non-null operator must be a NUL-terminated name.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_binop_trait_method(
    operator: Name,
) -> Name {
    if operator.is_null() {
        return null();
    }
    // SAFETY: The caller lends a terminated token for the comparison.
    let name = match unsafe { CStr::from_ptr(operator) }.to_bytes() {
        b"+" => c"add",
        b"-" => c"sub",
        b"*" => c"mul",
        b"/" => c"div",
        b"%" => c"rem",
        b"&" => c"bitand",
        b"|" => c"bitor",
        b"^" => c"bitxor",
        b"<<" => c"shl",
        b">>" => c"shr",
        _ => return null(),
    };
    ffi_output::c_str(name)
}

/// # Safety
/// The context, registry, receiver, method, and source node stay live.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_emit_operator(
    ctx: *mut c_void,
    registry: *const TypeRegistry,
    receiver: Type,
    method: Name,
    site: &RawNode,
    inject_calls: c_int,
) {
    if ctx.is_null() || receiver.is_null() || method.is_null() {
        return;
    }
    // SAFETY: Types and their fields live in the native arena or registry.
    unsafe {
        let mut view = cbm_rust_type_view(receiver);
        while matches!(view.kind, REFERENCE | POINTER) {
            view = cbm_rust_type_view(view.inner);
        }
        if view.kind != NAMED
            || view.name.is_null()
            || is_primitive(CStr::from_ptr(view.name).to_bytes())
        {
            return;
        }
        let row = cbm_rust_resolve_trait_method(
            ctx,
            registry,
            view.name,
            method,
            null_mut(),
            null_mut(),
        );
        if row.is_null() {
            return;
        }
        let callee = cbm_rust_statement_function_qn(row);
        if callee.is_null() {
            return;
        }
        let mut start = 0;
        let mut end = 0;
        let mapped = if site.is_null() {
            false
        } else {
            let range = Node::from_root(site).range();
            cbm_rust_map_source_range(
                ctx,
                range.start as u32,
                range.end as u32,
                &mut start,
                &mut end,
            )
        };
        let range = mapped.then_some((start, end));
        emit_operator(ctx, CStr::from_ptr(callee), range, inject_calls);
    }
}
