//! Collect trait bounds from Rust generic and where clauses.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null};

use crate::ffi_output;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};
use crate::node_helpers::cbm_node_text;
use crate::rust_statement::cbm_rust_statement_resolve_path;

type Name = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct Bound {
    parameter: Name,
    trait_name: Name,
}

#[repr(C)]
struct Bounds {
    arena: *mut Arena,
    entries: *mut *mut Bound,
    count: *mut c_int,
}

unsafe extern "C" {
    fn cbm_rust_bounds_view(ctx: *mut c_void) -> Bounds;
}

impl Bounds {
    /// # Safety
    /// The caller lends live strings and exclusive access to the native table.
    unsafe fn record(&self, parameter: Name, trait_name: Name) {
        if parameter.is_null() || trait_name.is_null() {
            return;
        }
        // SAFETY: The view holds the initialized fields of the current context.
        unsafe {
            let count = *self.count;
            let Some(next) = count.checked_add(1) else {
                return;
            };
            let index = count as usize;
            if index.is_multiple_of(8) {
                let Some(bytes) = (index + 8).checked_mul(size_of::<Bound>())
                else {
                    return;
                };
                let grown = cbm_arena_alloc(self.arena, bytes).cast::<Bound>();
                if grown.is_null() {
                    return;
                }
                if index > 0 && !(*self.entries).is_null() {
                    ptr::copy_nonoverlapping(*self.entries, grown, index);
                    ffi_output::written(grown, index);
                }
                ffi_output::write(self.entries, grown);
            }
            let row = Bound {
                parameter: cbm_arena_strdup(self.arena, parameter),
                trait_name: cbm_arena_strdup(self.arena, trait_name),
            };
            ffi_output::write((*self.entries).add(index), row);
            ffi_output::write(self.count, next);
        }
    }
}

/// The trait named by one bound, without its arguments. Lifetimes and
/// `?Sized` name none.
fn trait_node(bound: Node<'_>) -> Option<Node<'_>> {
    match bound.kind().to_bytes() {
        b"type_identifier" | b"scoped_type_identifier" => Some(bound),
        b"generic_type" => bound.field(c"type"),
        b"function_type" => bound.field(c"trait"),
        b"higher_ranked_trait_bound" => {
            bound.field(c"type").and_then(trait_node)
        }
        _ => None,
    }
}

/// # Safety
/// The caller lends a live context and a NUL-terminated name if non-null.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_lookup_type_param_bound(
    ctx: *mut c_void,
    parameter: Name,
) -> Name {
    if ctx.is_null() || parameter.is_null() {
        return null();
    }
    // SAFETY: The table and its borrowed strings live in the native context.
    unsafe {
        let table = cbm_rust_bounds_view(ctx);
        let name = CStr::from_ptr(parameter);
        for index in 0..(*table.count).max(0) as usize {
            let row = &*(*table.entries).add(index);
            if !row.parameter.is_null() && CStr::from_ptr(row.parameter) == name
            {
                return row.trait_name;
            }
        }
    }
    null()
}

/// Record the bounds of a function's type parameters in source order.
///
/// # Safety
/// The caller lends a live context and a function node from its source.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_collect_bounds(
    ctx: *mut c_void,
    source: Name,
    function: &RawNode,
) {
    if ctx.is_null() || source.is_null() || function.is_null() {
        return;
    }
    // SAFETY: The tree, source and context stay live through the whole walk.
    unsafe {
        let table = cbm_rust_bounds_view(ctx);
        let text = |node: Node<'_>| {
            cbm_node_text(table.arena.cast(), *node.as_raw(), source)
        };
        let function = Node::from_root(function);
        // The pinned grammar gives the where clause no field name.
        let where_clause = function
            .named_children()
            .find(|child| child.kind() == c"where_clause");
        let clauses = [function.field(c"type_parameters"), where_clause];
        for row in clauses.into_iter().flatten().flat_map(Node::named_children) {
            // A bound on `&T` or `Vec<T>` says nothing about `T`.
            let Some(parameter) = row
                .field(c"name")
                .or_else(|| row.field(c"left"))
                .filter(|node| node.kind() == c"type_identifier")
            else {
                continue;
            };
            let Some(bounds) = row.field(c"bounds") else {
                continue;
            };
            for name in bounds.named_children().filter_map(trait_node) {
                let path = cbm_rust_statement_resolve_path(ctx, text(name));
                table.record(text(parameter), path);
            }
        }
    }
}
