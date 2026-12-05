//! Call traversal under a configured C test owner.

use std::ffi::{c_char, c_int, c_void};

use crate::ffi_output::{write, written};
use crate::native_scope::Scope;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_strdup};

type Name = *const c_char;

#[repr(C)]
struct Context {
    native: *mut c_void,
    arena: *mut Arena,
    owners: *const c_void,
    own_names: bool,
    seen: *mut c_int,
    error: *mut bool,
    function: *mut Name,
    scope: *mut *mut Scope,
    fp_count: *mut c_int,
    owner: unsafe extern "C" fn(*const c_void, *const RawNode) -> Name,
    body: unsafe extern "C" fn(
        *const c_void,
        *const RawNode,
        *mut RawNode,
    ) -> bool,
    push_scope: unsafe extern "C" fn(*mut Arena, *mut Scope) -> *mut Scope,
    walk: unsafe extern "C" fn(*mut c_void, *const RawNode),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_walk_configured_owner(
    ctx: &Context,
    node: RawNode,
) -> bool {
    // SAFETY: C lends owner evidence for this tree and writable context slots.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        if !matches!(
            node.kind().to_bytes(),
            b"function_definition" | b"compound_statement"
        ) {
            return false;
        }
        written(node.as_raw(), 1);
        let mut owner = (ctx.owner)(ctx.owners, node.as_raw());
        if owner.is_null() {
            return false;
        }
        let mut body = RawNode::NULL;
        if !(ctx.body)(ctx.owners, node.as_raw(), &mut body) || body.is_null() {
            write(ctx.error, true);
            return true;
        }
        write(ctx.seen, ctx.seen.read() + 1);
        if ctx.own_names {
            owner = cbm_arena_strdup(ctx.arena, owner);
            if owner.is_null() {
                write(ctx.error, true);
                return true;
            }
        }
        let saved_function = ctx.function.read();
        let saved_scope = ctx.scope.read();
        let saved_fp_count = ctx.fp_count.read();
        write(ctx.function, owner);
        let scope = (ctx.push_scope)(ctx.arena, saved_scope);
        write(ctx.scope, scope);
        if scope.is_null() {
            write(ctx.error, true);
        } else {
            // The compound statement can itself be the proved owner scope.
            // Starting with its children avoids entering that scope twice.
            let body = BorrowedNode::from_root(&body);
            for child in body.children() {
                written(child.as_raw(), 1);
                (ctx.walk)(ctx.native, child.as_raw());
            }
        }
        write(ctx.fp_count, saved_fp_count);
        write(ctx.scope, saved_scope);
        write(ctx.function, saved_function);
        true
    }
}
