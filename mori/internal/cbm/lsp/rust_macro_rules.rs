//! Collect macro_rules! definitions and find the visible rule set at a call.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null, null_mut};
use std::slice;

use crate::ffi_output;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strdup};
use crate::node_helpers::{cbm_arena_strndup, cbm_node_text};

type Name = *const c_char;
type Row = *mut Rule;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Rule {
    pub(super) name: Name,
    pub(super) pattern: Name,
    pub(super) pattern_len: c_int,
    pub(super) transcriber: Name,
    pub(super) transcriber_len: c_int,
    pub(super) definition_start: u32,
    pub(super) definition_end: u32,
    pub(super) scope_start: u32,
    pub(super) scope_end: u32,
}

#[repr(C)]
pub(super) struct Rules {
    pub(super) arena: *mut Arena,
    pub(super) source: Name,
    pub(super) root_source: Name,
    pub(super) rows: *mut *mut Row,
    pub(super) count: *mut c_int,
    pub(super) origin: u32,
    pub(super) has_origin: bool,
}

unsafe extern "C" {
    pub(super) fn cbm_rust_macro_rules_view(ctx: *mut c_void) -> Rules;
}

pub(super) fn strip_outer(text: &[u8]) -> &[u8] {
    let [open, inside @ .., close] = text else {
        return text;
    };
    if matches!((*open, *close), (b'{', b'}') | (b'(', b')') | (b'[', b']')) {
        inside
    } else {
        text
    }
}

impl Rules {
    /// # Safety
    /// The node must borrow the live tree and source of this file.
    pub(super) unsafe fn text(&self, node: Node<'_>) -> Name {
        // SAFETY: The caller lends all the native data used to copy this range.
        unsafe { cbm_node_text(self.arena.cast(), *node.as_raw(), self.source) }
    }

    /// # Safety
    /// Non-null nodes must belong to the current file.
    unsafe fn inner_text(&self, node: Option<Node<'_>>) -> (Name, c_int) {
        // SAFETY: The node borrows the current source, and its text is arena-owned.
        unsafe {
            let text = node.map_or(null(), |node| self.text(node));
            if text.is_null() {
                return (text, 0);
            }
            let inner = strip_outer(CStr::from_ptr(text).to_bytes());
            let copy = cbm_arena_strndup(
                self.arena.cast(),
                inner.as_ptr().cast(),
                inner.len(),
            );
            (copy.cast_const(), inner.len() as c_int)
        }
    }

    /// # Safety
    /// The four nodes and name must remain live in the current file.
    unsafe fn record(
        &self,
        name: Name,
        pattern: Option<Node<'_>>,
        transcriber: Node<'_>,
        definition: Node<'_>,
        scope: Node<'_>,
    ) {
        // SAFETY: The context exclusively lends the row table and arena.
        unsafe {
            let count = *self.count;
            let Some(next) = count.checked_add(1) else {
                return;
            };
            let index = count as usize;
            if index.is_multiple_of(16) {
                let Some(bytes) = (index + 16).checked_mul(size_of::<Row>())
                else {
                    return;
                };
                let grown = cbm_arena_alloc(self.arena, bytes).cast::<Row>();
                if grown.is_null() {
                    return;
                }
                if index > 0 && !(*self.rows).is_null() {
                    ptr::copy_nonoverlapping(*self.rows, grown, index);
                    ffi_output::written(grown, index);
                }
                ffi_output::write(self.rows, grown);
            }
            let row =
                cbm_arena_alloc(self.arena, size_of::<Rule>()).cast::<Rule>();
            if row.is_null() {
                return;
            }
            let name = cbm_arena_strdup(self.arena, name);
            let definition = definition.range();
            let scope = scope.range();
            let (pattern, pattern_len) = self.inner_text(pattern);
            let (transcriber, transcriber_len) =
                self.inner_text(Some(transcriber));
            ffi_output::write(
                row,
                Rule {
                    name,
                    pattern,
                    pattern_len,
                    transcriber,
                    transcriber_len,
                    definition_start: definition.start as u32,
                    definition_end: definition.end as u32,
                    scope_start: scope.start as u32,
                    scope_end: scope.end as u32,
                },
            );
            ffi_output::write((*self.rows).add(index), row);
            ffi_output::write(self.count, next);
        }
    }

    /// # Safety
    /// The context must lend the live tree and source of the same file.
    unsafe fn collect(&self, root: Node<'_>) {
        // SAFETY: Each visited child borrows the current root tree.
        unsafe {
            for child in root.children() {
                match child.kind().to_bytes() {
                    b"macro_definition" => {
                        let Some(name) = child.field(c"name") else {
                            continue;
                        };
                        let name = self.text(name);
                        if name.is_null() {
                            continue;
                        }
                        for rule in child
                            .named_children()
                            .filter(|rule| rule.kind() == c"macro_rule")
                        {
                            if let Some(transcriber) = rule.field(c"right") {
                                self.record(
                                    name,
                                    rule.field(c"left"),
                                    transcriber,
                                    child,
                                    root,
                                );
                            }
                        }
                    }
                    b"mod_item" => {
                        if let Some(body) = child.field(c"body") {
                            self.collect(body);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// # Safety
    /// Rows and the lookup name must stay live in the current context.
    unsafe fn visible(&self, name: &CStr, position: u32) -> Row {
        // SAFETY: The context lends the initialized row pointers and their data.
        unsafe {
            let rows = *self.rows;
            if rows.is_null() {
                return null_mut();
            }
            let mut best: Row = null_mut();
            let mut best_width = u32::MAX;
            let mut best_start = 0;
            for index in 0..(*self.count).max(0) as usize {
                let row = *rows.add(index);
                let Some(rule) = row.as_ref() else { continue };
                if rule.name.is_null()
                    || CStr::from_ptr(rule.name) != name
                    || position < rule.definition_end
                    || position < rule.scope_start
                    || position > rule.scope_end
                {
                    continue;
                }
                let width = rule.scope_end.wrapping_sub(rule.scope_start);
                if best.is_null()
                    || width < best_width
                    || (width == best_width
                        && rule.definition_start > best_start)
                {
                    best = row;
                    best_width = width;
                    best_start = rule.definition_start;
                }
            }
            best
        }
    }
}

/// # Safety
/// The root must borrow the live source and tree stored in the context.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_collect_macro_rules(
    ctx: *mut c_void,
    root: &RawNode,
) {
    if ctx.is_null() || root.is_null() {
        return;
    }
    // SAFETY: The caller lends compatible native context and tree data.
    unsafe { cbm_rust_macro_rules_view(ctx).collect(Node::from_root(root)) };
}

/// # Safety
/// The context, optional invocation, and name must follow the native ABI.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_visible_macro_definition(
    ctx: *mut c_void,
    name: Name,
    invocation: &RawNode,
) -> Row {
    if ctx.is_null() || name.is_null() {
        return null_mut();
    }
    // SAFETY: The invocation only supplies coordinates in the original file.
    unsafe {
        let rules = cbm_rust_macro_rules_view(ctx);
        let position = if rules.has_origin {
            rules.origin
        } else if rules.source == rules.root_source && !invocation.is_null() {
            Node::from_root(invocation).range().start as u32
        } else {
            return null_mut();
        };
        rules.visible(CStr::from_ptr(name), position)
    }
}

/// # Safety
/// The native caller lends the input span and both output locations.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_macro_strip_outer(
    text: Name,
    len: c_int,
    output: *mut Name,
    output_len: *mut c_int,
) {
    // SAFETY: The C caller supplies readable bytes and exclusive output slots.
    unsafe {
        let (text, len) = if len >= 2 && !text.is_null() {
            let inside =
                strip_outer(slice::from_raw_parts(text.cast(), len as usize));
            (inside.as_ptr().cast(), inside.len() as c_int)
        } else {
            (text, len)
        };
        ffi_output::write(output, text);
        ffi_output::write(output_len, len);
    }
}
