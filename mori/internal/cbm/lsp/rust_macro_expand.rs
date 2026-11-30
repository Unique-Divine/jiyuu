//! Reparse Rust macro transcribers and expression arguments for call resolution.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

use crate::ffi_output;
use crate::lang_specs::{cbm_ts_language, lang};
use crate::native_parser::{
    RawParser, RawTree, ts_parser_delete, ts_parser_new, ts_parser_parse_string,
    ts_parser_set_language, ts_tree_delete,
};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::node_helpers::cbm_arena_strndup;
use crate::php_names::cbm_arena_sprintf;
use crate::rust_call_output::cbm_rust_map_source_range;
use crate::rust_macro_rules::{
    Rule, Rules, cbm_rust_macro_rules_view, cbm_rust_visible_macro_definition,
    strip_outer,
};
use crate::rust_macro_text::{
    Bindings, cbm_rust_macro_match, cbm_rust_macro_substitute,
};

type Name = *const c_char;

#[repr(C)]
struct State {
    source: *mut Name,
    length: *mut c_int,
    depth: *mut c_int,
    inject_calls: *mut c_int,
    map_active: *mut bool,
    map_start: *mut u32,
    map_end: *mut u32,
    original_start: *mut u32,
    emit_start: *mut u32,
    emit_end: *mut u32,
}

unsafe extern "C" {
    fn cbm_rust_macro_expand_state(ctx: *mut c_void) -> State;
    fn cbm_rust_macro_memo_seen(
        ctx: *mut c_void,
        tag: u8,
        name: Name,
        body: Name,
        reset: bool,
    ) -> bool;
    fn cbm_rust_macro_root(tree: *mut RawTree, root: &mut RawNode) -> bool;
    fn cbm_rust_macro_resolve_calls(ctx: *mut c_void, node: &RawNode);
}

const ARGUMENT_PREFIX: &CStr = c"fn __cbm_macro_args() { let _ = (";

enum Expansion {
    Transcriber,
    Arguments { start: u32, length: u32 },
}

struct Parsed {
    parser: *mut RawParser,
    tree: *mut RawTree,
}

impl Drop for Parsed {
    fn drop(&mut self) {
        // SAFETY: This owner holds both native handles until the walk finishes.
        unsafe {
            ts_tree_delete(self.tree);
            ts_parser_delete(self.parser);
        }
    }
}

impl Parsed {
    /// # Safety
    /// The input covers the advertised length and stays live during parsing.
    unsafe fn new(source: Name, length: u32) -> Option<Self> {
        // SAFETY: The grammar is static and the input stays live.
        unsafe {
            let parser = ts_parser_new();
            if parser.is_null() {
                return None;
            }
            ts_parser_set_language(parser, cbm_ts_language(lang::RUST));
            let tree = ts_parser_parse_string(parser, null(), source, length);
            if tree.is_null() {
                ts_parser_delete(parser);
                return None;
            }
            Some(Self { parser, tree })
        }
    }
}

/// # Safety
/// Each callback borrows a live node and the context that owns the result.
unsafe fn resolve(ctx: *mut c_void, node: Node<'_>) {
    let raw = node.as_raw();
    // SAFETY: C will borrow only this initialized node through the callback.
    unsafe {
        ffi_output::written(raw, 1);
        cbm_rust_macro_resolve_calls(ctx, raw);
    }
}

impl State {
    /// # Safety
    /// The context, tree, and synthetic source must remain live for the walk.
    unsafe fn walk_body(
        &self,
        ctx: *mut c_void,
        body: Node<'_>,
        source: &CStr,
        expansion: &Expansion,
    ) {
        // SAFETY: A state view holds the native context's initialized fields.
        // Restore them after visiting this one body before using another tree.
        unsafe {
            let saved_source = *self.source;
            let saved_len = *self.length;
            let saved_map = (
                *self.map_active,
                *self.map_start,
                *self.map_end,
                *self.original_start,
            );
            let saved_emit = (*self.emit_start, *self.emit_end);
            match *expansion {
                Expansion::Transcriber => {
                    ffi_output::write(self.map_active, false);
                    ffi_output::write(self.emit_start, 0);
                    ffi_output::write(self.emit_end, 0);
                }
                Expansion::Arguments { start, length } => {
                    let mut original_start = 0;
                    let mut original_end = 0;
                    let mapped = cbm_rust_map_source_range(
                        ctx,
                        start,
                        start.wrapping_add(length),
                        &mut original_start,
                        &mut original_end,
                    );
                    ffi_output::write(self.map_active, mapped);
                    if mapped {
                        let prefix = ARGUMENT_PREFIX.to_bytes().len() as u32;
                        ffi_output::write(self.map_start, prefix);
                        ffi_output::write(
                            self.map_end,
                            prefix.wrapping_add(length),
                        );
                        ffi_output::write(self.original_start, original_start);
                    }
                    ffi_output::write(self.inject_calls, *self.inject_calls + 1);
                }
            }
            ffi_output::write(self.source, source.as_ptr());
            ffi_output::write(self.length, source.to_bytes().len() as c_int);
            resolve(ctx, body);
            ffi_output::write(self.source, saved_source);
            ffi_output::write(self.length, saved_len);
            ffi_output::write(self.map_active, saved_map.0);
            ffi_output::write(self.map_start, saved_map.1);
            ffi_output::write(self.map_end, saved_map.2);
            ffi_output::write(self.original_start, saved_map.3);
            match expansion {
                Expansion::Transcriber => {
                    ffi_output::write(self.emit_start, saved_emit.0);
                    ffi_output::write(self.emit_end, saved_emit.1);
                }
                Expansion::Arguments { .. } => {
                    ffi_output::write(self.inject_calls, *self.inject_calls - 1);
                }
            }
        }
    }

    /// # Safety
    /// The source is arena-owned and remains live through any recursive calls.
    unsafe fn walk(&self, ctx: *mut c_void, source: Name, expansion: Expansion) {
        if source.is_null() {
            return;
        }
        // SAFETY: The caller lends the live, terminated synthetic source.
        unsafe {
            let source = CStr::from_ptr(source);
            let Some(parsed) =
                Parsed::new(source.as_ptr(), source.to_bytes().len() as u32)
            else {
                return;
            };
            let mut root = RawNode::NULL;
            let has_error = cbm_rust_macro_root(parsed.tree, &mut root);
            if has_error && matches!(expansion, Expansion::Arguments { .. }) {
                return;
            }
            ffi_output::write(self.depth, *self.depth + 1);
            for body in Node::from_root(&root)
                .children()
                .filter(|node| node.kind() == c"function_item")
                .filter_map(|node| node.field(c"body"))
            {
                self.walk_body(ctx, body, source, &expansion);
            }
            ffi_output::write(self.depth, *self.depth - 1);
        }
    }
}

/// # Safety
/// The rule table and definition must be borrowed from the same context.
unsafe fn transcriber(
    rules: &Rules,
    definition: &Rule,
    name: &CStr,
    args: Option<&[u8]>,
) -> Name {
    // SAFETY: The context owns the rule table, captured text, and output arena.
    unsafe {
        let mut bindings = Bindings::empty();
        let mut selected = None;
        for &row in slice::from_raw_parts(*rules.rows, *rules.count as usize) {
            let Some(row) = row.as_ref() else { continue };
            if row.name.is_null()
                || CStr::from_ptr(row.name) != name
                || row.definition_start != definition.definition_start
                || row.scope_start != definition.scope_start
                || row.scope_end != definition.scope_end
            {
                continue;
            }
            bindings = Bindings::empty();
            if !row.pattern.is_null()
                && args.is_some_and(|input| {
                    cbm_rust_macro_match(
                        row.pattern.cast(),
                        row.pattern_len,
                        input.as_ptr(),
                        input.len() as c_int,
                        &mut bindings,
                    )
                })
            {
                selected = Some(row);
                break;
            }
            selected.get_or_insert(row);
        }
        let Some(row) = selected
            .filter(|row| !row.transcriber.is_null() && row.transcriber_len > 0)
        else {
            return null();
        };
        cbm_rust_macro_substitute(
            rules.arena,
            row.transcriber.cast(),
            row.transcriber_len,
            &bindings,
        )
    }
}

/// # Safety
/// The resolver context and the invocation's source must stay live.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_expand_user_macro(
    ctx: *mut c_void,
    name: Name,
    invocation: &RawNode,
) {
    if ctx.is_null() || name.is_null() {
        return;
    }
    // SAFETY: The caller lends all context data and the original invocation.
    unsafe {
        let state = cbm_rust_macro_expand_state(ctx);
        let depth = *state.depth;
        if depth >= 8 {
            return;
        }
        let Some(definition) =
            cbm_rust_visible_macro_definition(ctx, name, invocation).as_ref()
        else {
            return;
        };
        let rules = cbm_rust_macro_rules_view(ctx);
        let args = (!invocation.is_null())
            .then(|| Node::from_root(invocation))
            .and_then(|node| node.field(c"arguments"))
            .map(|node| rules.text(node))
            .filter(|text| !text.is_null())
            .map(|text| strip_outer(CStr::from_ptr(text).to_bytes()));
        let text = transcriber(&rules, definition, CStr::from_ptr(name), args);
        if text.is_null()
            || cbm_rust_macro_memo_seen(ctx, 3, name, text, depth == 0)
        {
            return;
        }
        let source = cbm_arena_sprintf(
            rules.arena,
            ffi_output::c_str(c"fn __cbm_macro_expand() { %s; }\n"),
            text,
        );
        state.walk(ctx, source, Expansion::Transcriber);
    }
}

/// # Safety
/// The resolver context and the invocation's source must stay live.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_resolve_macro_args(
    ctx: *mut c_void,
    invocation: &RawNode,
) {
    if ctx.is_null() || invocation.is_null() {
        return;
    }
    // SAFETY: The caller lends live context and a node from its current source.
    unsafe {
        let state = cbm_rust_macro_expand_state(ctx);
        let depth = *state.depth;
        if depth >= 8 {
            return;
        }
        let Some(args) = Node::from_root(invocation)
            .children()
            .find(|node| node.kind() == c"token_tree")
        else {
            return;
        };
        let rules = cbm_rust_macro_rules_view(ctx);
        let text = rules.text(args);
        if text.is_null() {
            return;
        }
        let inner = strip_outer(CStr::from_ptr(text).to_bytes());
        if inner.is_empty() {
            return;
        }
        let inner_copy = cbm_arena_strndup(
            rules.arena.cast(),
            inner.as_ptr().cast(),
            inner.len(),
        );
        if inner_copy.is_null()
            || (depth > 0
                && cbm_rust_macro_memo_seen(ctx, 4, inner_copy, null(), false))
        {
            return;
        }
        let source = cbm_arena_sprintf(
            rules.arena,
            ffi_output::c_str(c"%s%s); }\n"),
            ffi_output::c_str(ARGUMENT_PREFIX),
            inner_copy,
        );
        let offset = inner.as_ptr().offset_from(text.cast());
        let start = (args.range().start as u32).wrapping_add(offset as u32);
        state.walk(
            ctx,
            source,
            Expansion::Arguments {
                start,
                length: inner.len() as u32,
            },
        );
    }
}

/// # Safety
/// All token nodes and the resolver context must belong to the same live file.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_walk_macro_tokens(
    ctx: *mut c_void,
    root: &RawNode,
) {
    /// # Safety
    /// The context and borrowed token tree must stay live.
    unsafe fn walk(ctx: *mut c_void, node: Node<'_>) {
        // SAFETY: Every child lives in the original macro's token tree.
        unsafe {
            match node.kind().to_bytes() {
                b"call_expression" | b"macro_invocation"
                | b"field_expression" => resolve(ctx, node),
                _ => {
                    for child in node.children() {
                        walk(ctx, child);
                    }
                }
            }
        }
    }
    if !root.is_null() {
        // SAFETY: The caller lends a node from the live native tree.
        unsafe { walk(ctx, Node::from_root(root)) };
    }
}
