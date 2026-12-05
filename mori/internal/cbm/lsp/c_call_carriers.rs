//! Select native C-family field, callable argument, and destructor carriers.

use std::ffi::{c_char, c_void};
use std::ptr::null;

use crate::c_member_lookup::type_name;
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::Type;
use crate::java_access::cbm_type_is_unknown;
use crate::native_calls::CallArray;
use crate::native_scope::{Scope, cbm_scope_contains};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::RegisteredType;
use crate::resolver::SourceSite;

type Name = *const c_char;
type Record = *const RegisteredType;

#[repr(C)]
struct Context {
    ast: Ast,
    scope: *const Scope,
    active: bool,
    cpp: bool,
    seen_field: unsafe extern "C" fn(*mut c_void, Name, Name) -> bool,
    field_owner: unsafe extern "C" fn(*mut c_void, Name, Name) -> Record,
    type_owner: unsafe extern "C" fn(*mut c_void, Name) -> Record,
    emit_field: unsafe extern "C" fn(*mut c_void, Name, Name),
    pointer_target: unsafe extern "C" fn(*mut c_void, Name) -> Name,
    function_target: unsafe extern "C" fn(*mut c_void, Name) -> Name,
    emit_reference:
        unsafe extern "C" fn(*mut c_void, Name, Name, *const RawNode),
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_publish_field_owner(
    ctx: &Context,
    receiver: Name,
    field: Name,
) {
    if !ctx.active || receiver.is_null() || field.is_null() {
        return;
    }
    // SAFETY: C lends the registry, terminated names, and row callbacks.
    unsafe {
        if *field == 0 || !(ctx.seen_field)(ctx.ast.native, receiver, field) {
            return;
        }
        let mut owner = (ctx.field_owner)(ctx.ast.native, receiver, field);
        if owner.is_null() && ctx.cpp {
            // A known C++ receiver with no such project field blocks the
            // pipeline's bare-name fallback. C retains the fallback.
            owner = (ctx.type_owner)(ctx.ast.native, receiver);
        }
        if !owner.is_null() {
            // CBMRegisteredType starts with its qualified-name pointer.
            let qualified = owner.cast::<Name>().read();
            if !qualified.is_null() {
                (ctx.emit_field)(ctx.ast.native, qualified, field);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_emit_field_reference(
    ctx: &Context,
    node: RawNode,
) {
    if !ctx.active {
        return;
    }
    // SAFETY: C lends the field node, resolver, and live type arena.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let (Some(argument), Some(field)) =
            (node.field(c"argument"), node.field(c"field"))
        else {
            return;
        };
        if field.kind() != c"field_identifier" {
            return;
        }
        let field = ctx.ast.text(field);
        if field.is_null() || *field == 0 {
            return;
        }
        let object = ctx.ast.eval(Some(argument));
        if cbm_type_is_unknown(object) {
            return;
        }
        let arrow = node
            .indexed_children()
            .any(|child| !child.is_named() && child.kind() == c"->");
        let receiver = type_name(c_simplify_type(ctx.ast.native, object, arrow));
        cbm_rust_c_publish_field_owner(ctx, receiver, field);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_resolve_callable_arguments(
    ctx: &Context,
    call: RawNode,
) {
    // SAFETY: C lends the call node and the lexical state for its arguments.
    unsafe {
        let call = BorrowedNode::from_root(&call);
        let Some(arguments) = call.field(c"arguments") else {
            return;
        };
        for argument in named(arguments) {
            if argument.kind() != c"identifier" {
                continue;
            }
            let name = ctx.ast.text(argument);
            if name.is_null() || *name == 0 {
                continue;
            }
            let mut target = (ctx.pointer_target)(ctx.ast.native, name);
            if target.is_null() {
                if cbm_scope_contains(ctx.scope, name) {
                    continue;
                }
                target = (ctx.function_target)(ctx.ast.native, name);
            }
            if !target.is_null() {
                written(argument.as_raw(), 1);
                (ctx.emit_reference)(
                    ctx.ast.native,
                    target,
                    name,
                    argument.as_raw(),
                );
            }
        }
    }
}

#[repr(C)]
struct DestructorCarrier {
    name: Name,
    caller: Name,
    site: SourceSite,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_destructor_leaf(
    carrier: &DestructorCarrier,
    calls: &CallArray,
) -> Name {
    // SAFETY: C lends the carrier and resolved rows through the one selection.
    unsafe {
        if carrier.name.is_null()
            || libc::strcmp(carrier.name, c_str(c"~")) != 0
            || carrier.site.end <= carrier.site.start
        {
            return null();
        }
        for i in 0..calls.count as isize {
            let row = &*calls.items.offset(i);
            if row.strategy.is_null()
                || libc::strcmp(row.strategy, c_str(c"lsp_destructor")) != 0
                || row.callee.is_null()
                || row.caller.is_null()
                || carrier.caller.is_null()
                || libc::strcmp(row.caller, carrier.caller) != 0
                || row.site != carrier.site
            {
                continue;
            }
            let dot = libc::strrchr(row.callee, b'.'.into());
            let leaf = if dot.is_null() {
                row.callee
            } else {
                dot.add(1)
            };
            return if *leaf as u8 == b'~' && *leaf.add(1) != 0 {
                leaf
            } else {
                null()
            };
        }
        null()
    }
}
