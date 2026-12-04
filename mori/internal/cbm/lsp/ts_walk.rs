//! Pending AST nodes and implicit return selection in the TypeScript resolver.

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::mem::size_of;
use std::ptr::null_mut;
use std::slice;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, cbm_arena_alloc};
use crate::ts_type_text::ffi::mark_written;

const INLINE_CAPACITY: usize = 256;

unsafe extern "C" {
    fn cbm_walk_stack_reserve(
        items: *mut *mut c_void,
        capacity: *mut c_int,
        need: c_int,
        entry_size: usize,
        inline: *const c_void,
        walker: *const c_char,
    ) -> bool;
    fn cbm_walk_stack_release(items: *mut c_void, inline: *const c_void);
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

pub(crate) type Overflow = unsafe extern "C" fn(c_int, c_uint, *const c_char);
type Evaluate = unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type;

/// Copy direct children in source order, including anonymous nodes, in one
/// cursor pass. Return a null pointer and zero count on allocation failure.
///
/// # Safety
/// The count must be non-null, aligned, and exclusively writable for the call.
/// Use the returned array while its arena storage is live. Use the copied nodes
/// while the syntax tree they borrow is live.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_ts_collect_children(
    arena: *mut Arena,
    node: RawNode,
    out_count: &mut c_uint,
) -> *mut RawNode {
    *out_count = 0;
    // SAFETY: The caller keeps the tree live. The arena allocates enough
    // aligned space for every node that the cursor can write.
    unsafe {
        let count = node.child_count() as usize;
        let Some(bytes) = count.checked_mul(size_of::<RawNode>()) else {
            return null_mut();
        };
        let nodes = cbm_arena_alloc(arena, bytes).cast::<RawNode>();
        if nodes.is_null() {
            return null_mut();
        }
        for (i, child) in node.children().take(count).enumerate() {
            nodes.add(i).write(child);
            *out_count += 1;
        }
        mark_written(slice::from_raw_parts(nodes, *out_count as usize));
        nodes
    }
}

/// # Safety
/// The caller lends the walker label to the error reporter if addition fails.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_walk_pending_count(
    top: c_int,
    count: c_uint,
    walker: *const c_char,
    overflow: Overflow,
) -> c_int {
    if let Some(need) = c_int::try_from(count)
        .ok()
        .and_then(|count| top.checked_add(count))
        .filter(|_| top >= 0)
    {
        return need;
    }
    // SAFETY: The caller lends the walker label to the callback.
    unsafe { overflow(top, count, walker) };
    -1
}

struct Stack {
    items: *mut RawNode,
    capacity: c_int,
    top: c_int,
}

impl Stack {
    /// The caller lends a live stack, its original inline storage, and error callback.
    unsafe fn reserve(
        &mut self,
        count: c_uint,
        inline: *const RawNode,
        walker: *const c_char,
        overflow: Overflow,
    ) -> bool {
        // SAFETY: The C helper borrows this stack's storage and walker label.
        unsafe {
            let need = cbm_rust_ts_walk_pending_count(
                self.top, count, walker, overflow,
            );
            mark_written(slice::from_ref(&self.items));
            mark_written(slice::from_ref(&self.capacity));
            need >= 0
                && cbm_walk_stack_reserve(
                    (&raw mut self.items).cast(),
                    &mut self.capacity,
                    need,
                    size_of::<RawNode>(),
                    inline.cast(),
                    walker,
                )
        }
    }
}

/// # Safety
/// The caller lends a live tree and a stack whose prefix through top is initialized.
unsafe fn push_children(
    stack: &mut Stack,
    node: RawNode,
    inline: *const RawNode,
    walker: *const c_char,
    overflow: Overflow,
) -> bool {
    // SAFETY: The caller keeps the tree alive through the cursor iteration.
    unsafe {
        let count = node.child_count();
        if count == 0 {
            return true;
        }
        if !stack.reserve(count, inline, walker, overflow) {
            return false;
        }
        let first = stack.items.add(stack.top as usize);
        let mut pushed = 0;
        for child in node.children().take(count as usize) {
            first.add(pushed).write(child);
            pushed += 1;
        }
        mark_written(slice::from_raw_parts(first, pushed));
        stack.top += pushed as c_int;
        true
    }
}

/// # Safety
/// The caller lends a writable stack and a node that stays live for the walk.
unsafe fn push_node(
    stack: &mut Stack,
    node: RawNode,
    inline: *const RawNode,
    walker: *const c_char,
    overflow: Overflow,
) -> bool {
    // SAFETY: The caller lends the stack and its original inline storage.
    if !unsafe { stack.reserve(1, inline, walker, overflow) } {
        return false;
    }
    // SAFETY: The reserve call provides space for one new initialized node.
    unsafe {
        let slot = stack.items.add(stack.top as usize);
        slot.write(node);
        mark_written(slice::from_raw_parts(slot, 1));
    }
    stack.top += 1;
    true
}

/// The caller keeps the tree and the walk's diagnostic label live.
pub(crate) unsafe fn walk_signature_declarations(
    root: RawNode,
    walker: *const c_char,
    overflow: Overflow,
    mut visit: impl FnMut(RawNode, bool),
) {
    let mut inline = [RawNode::NULL; INLINE_CAPACITY];
    mark_written(&inline);
    let mut stack = Stack {
        items: inline.as_mut_ptr(),
        capacity: INLINE_CAPACITY as c_int,
        top: 0,
    };
    // SAFETY: All stack entries borrow the live tree and the inline storage
    // stays valid through any C-managed growth.
    unsafe {
        let mut walking =
            push_children(&mut stack, root, inline.as_ptr(), walker, overflow);
        while walking && stack.top > 0 {
            stack.top -= 1;
            let node = stack.items.add(stack.top as usize).read();
            if node.is_null() {
                continue;
            }
            match node.kind().to_bytes() {
                b"export_statement" | b"class_body" => {
                    walking = push_children(
                        &mut stack,
                        node,
                        inline.as_ptr(),
                        walker,
                        overflow,
                    );
                }
                b"class_declaration" => {
                    if let Some(body) = node.field(c"body") {
                        walking = push_node(
                            &mut stack,
                            body,
                            inline.as_ptr(),
                            walker,
                            overflow,
                        );
                    }
                }
                b"function_declaration" => visit(node, false),
                b"method_definition" => visit(node, true),
                _ => {}
            }
        }
        cbm_walk_stack_release(stack.items.cast(), inline.as_ptr().cast());
    }
}

/// # Safety
/// The resolver context and tree stay live for the evaluation callbacks.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_infer_return_from_body(
    context: *mut c_void,
    body: RawNode,
    evaluate: Evaluate,
    overflow: Overflow,
) -> Type {
    // SAFETY: The unknown singleton is static.
    let unknown = unsafe { cbm_type_unknown() };
    if body.is_null() {
        return unknown;
    }
    let mut inline = [RawNode::NULL; INLINE_CAPACITY];
    inline[0] = body;
    mark_written(&inline);
    let mut stack = Stack {
        items: inline.as_mut_ptr(),
        capacity: INLINE_CAPACITY as c_int,
        top: 1,
    };
    let mut found = unknown;
    while stack.top > 0 {
        stack.top -= 1;
        // SAFETY: Popped nodes are initialized and borrow the caller's live tree.
        let node = unsafe { stack.items.add(stack.top as usize).read() };
        if node.is_null() {
            continue;
        }
        match unsafe { node.kind() }.to_bytes() {
            b"return_statement" => {
                if let Some(expr) = unsafe { node.named_child(0) } {
                    let ty = unsafe { evaluate(context, &expr) };
                    if !ty.is_null() && !unsafe { cbm_type_is_unknown(ty) } {
                        found = ty;
                        break;
                    }
                }
            }
            b"function_declaration"
            | b"function_expression"
            | b"arrow_function"
            | b"method_definition" => {}
            _ => {
                // SAFETY: The node, inline storage, and stack remain live.
                if !unsafe {
                    push_children(
                        &mut stack,
                        node,
                        inline.as_ptr(),
                        c"ts_lsp_return_walk".as_ptr(),
                        overflow,
                    )
                } {
                    break;
                }
            }
        }
    }
    // SAFETY: Release only C-managed overflow storage, preserving the inline buffer.
    unsafe {
        cbm_walk_stack_release(stack.items.cast(), inline.as_ptr().cast())
    };
    found
}
