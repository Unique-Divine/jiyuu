//! Walk Kotlin call sites in source order through the resolver's handlers.

use std::ffi::{c_char, c_int, c_void};
use std::slice;

use crate::go_eval::native::Type;
use crate::kotlin_expression_nodes::cbm_kotlin_identifier_is_value_occurrence;
use crate::kotlin_for_statement::cbm_kotlin_process_for_statement;
use crate::kotlin_if_smart_cast::cbm_kotlin_process_if_expression;
use crate::kotlin_trailing_lambda::cbm_kotlin_process_call_with_lambda;
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_eval_expression_type};
use crate::kotlin_when_smart_cast::cbm_kotlin_process_when_expression;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry};

const CALL_REFERENCE: c_int = 1;

// CBMResolvedCall and CBMResolvedCallArray from cbm.h.
#[repr(C)]
struct ResolvedCall {
    caller: *const c_char,
    callee: *const c_char,
    strategy: *const c_char,
    confidence: f32,
    reason: *const c_char,
    kind: c_int,
    start: u32,
    end: u32,
    source_origin: c_int,
    signature: *const c_char,
}

#[repr(C)]
struct Calls {
    items: *const ResolvedCall,
    count: c_int,
    capacity: c_int,
}

unsafe extern "C" {
    fn cbm_kotlin_visit_navigation(ctx: *mut KotlinContext, node: &RawNode);
    fn cbm_kotlin_walk_bind_property(ctx: *mut KotlinContext, node: &RawNode);
}

struct Walk {
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    it_type: *mut Type,
    this_type: *mut Type,
    depth: *mut c_int,
    limit: c_int,
    calls: *const Calls,
}

impl Walk {
    // The output array is live and its rows are initialized by the resolver.
    unsafe fn has_reference_at(&self, node: BorrowedNode<'_>) -> bool {
        // SAFETY: The array is live and no callback runs during the lookup.
        let Some(calls) = (unsafe { self.calls.as_ref() }) else {
            return false;
        };
        if calls.count <= 0 {
            return false;
        }
        let site = node.named_children().last().unwrap_or(node).range();
        // SAFETY: Positive count denotes this many initialized native rows.
        unsafe { slice::from_raw_parts(calls.items, calls.count as usize) }
            .iter()
            .any(|call| {
                call.kind == CALL_REFERENCE
                    && call.start as usize == site.start
                    && call.end as usize == site.end
            })
    }

    // The depth slot is shared with resolver callbacks that re-enter the walk.
    unsafe fn visit(&self, node: &RawNode) {
        // SAFETY: The caller lends the depth slot and its tree for the walk.
        unsafe {
            if *self.depth >= self.limit {
                return;
            }
            *self.depth += 1;
            if !node.is_null() {
                self.visit_node(BorrowedNode::from_root(node));
            }
            *self.depth -= 1;
        }
    }

    unsafe fn visit_node(&self, node: BorrowedNode<'_>) {
        // SAFETY: The handlers borrow the live resolver context and tree.
        unsafe {
            match node.kind().to_bytes() {
                b"function_declaration"
                | b"class_declaration"
                | b"object_declaration"
                | b"lambda_literal"
                | b"anonymous_function" => return,
                b"callable_reference" => {
                    // Property binding may already have emitted this occurrence.
                    if !self.has_reference_at(node) {
                        cbm_kotlin_eval_expression_type(self.ctx, node.as_raw());
                    }
                    return;
                }
                b"call_expression" => {
                    // This handler walks non-callee children itself.
                    cbm_kotlin_process_call_with_lambda(
                        self.ctx,
                        self.arena,
                        self.registry,
                        self.scope,
                        self.it_type,
                        self.this_type,
                        node.as_raw(),
                    );
                    return;
                }
                b"navigation_expression" => {
                    cbm_kotlin_visit_navigation(self.ctx, node.as_raw())
                }
                b"if_expression" => {
                    cbm_kotlin_process_if_expression(
                        self.ctx,
                        self.arena,
                        self.scope,
                        node.as_raw(),
                    );
                    return;
                }
                b"when_expression" => {
                    cbm_kotlin_process_when_expression(
                        self.ctx,
                        self.arena,
                        self.scope,
                        node.as_raw(),
                    );
                    return;
                }
                b"for_statement" => {
                    cbm_kotlin_process_for_statement(
                        self.ctx,
                        self.arena,
                        self.scope,
                        node.as_raw(),
                    );
                    return;
                }
                b"property_declaration" => {
                    cbm_kotlin_walk_bind_property(self.ctx, node.as_raw())
                }
                b"identifier" | b"simple_identifier"
                    if cbm_kotlin_identifier_is_value_occurrence(
                        node.as_raw(),
                    ) =>
                {
                    cbm_kotlin_eval_expression_type(self.ctx, node.as_raw());
                }
                _ => {}
            }
            for child in node.indexed_children() {
                self.visit(child.as_raw());
            }
        }
    }
}

/// # Safety
/// The context, context slots, registry, arena, and syntax tree remain live.
/// Non-null calls points to the context's initialized output array.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_walk_calls(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    it_type: *mut Type,
    this_type: *mut Type,
    depth: *mut c_int,
    limit: c_int,
    calls: *const Calls,
    node: &RawNode,
) {
    let walk = Walk {
        ctx,
        arena,
        registry,
        scope,
        it_type,
        this_type,
        depth,
        limit,
        calls,
    };
    // SAFETY: The caller lends the live tree and resolver state.
    unsafe { walk.visit(node) };
}
