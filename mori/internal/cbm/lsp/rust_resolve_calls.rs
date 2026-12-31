//! Resolve Rust invocation and callable-reference edges.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};

use crate::ffi_output;
use crate::native_scope::{cbm_scope_contains, cbm_scope_lookup_callable};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_sprintf,
    cbm_registry_lookup_func, cbm_registry_lookup_type,
};
use crate::node_helpers::{cbm_arena_strndup, cbm_node_text};
use crate::rust_body_walk::{cbm_rust_body_eval, ffi_node};
use crate::rust_bounds::cbm_rust_lookup_type_param_bound;
use crate::rust_builtins::{cbm_rust_is_prelude_trait_method, is_primitive};
use crate::rust_call_output::{
    cbm_rust_emit_reference, cbm_rust_emit_resolved, cbm_rust_emit_unresolved,
    cbm_rust_map_source_range,
};
use crate::rust_cargo::{CargoManifest, cbm_cargo_find_member};
use crate::rust_dispatch::{
    cbm_rust_deref_step, cbm_rust_dispatch_type, cbm_rust_find_sole_trait_impl,
    cbm_rust_local_impl_method, cbm_rust_resolve_trait_method,
};
use crate::rust_expr_calls::{cbm_rust_expr_function, dereference};
use crate::rust_path::cbm_rust_path_strip_turbofish;
use crate::rust_statement::{
    NAMED, TEMPLATE, TypeView, cbm_rust_statement_resolve_path,
};
use crate::ts_member_lookup::cbm_registry_lookup_method_aliased;

type Name = *const c_char;
const SLICE: u32 = 3;
const BUILTIN: u32 = 9;
const TRAIT_IMPL: u32 = 1 << 8;
const DIRECT: f32 = 0.95;
const TRAIT_SOLE: f32 = 0.92;
const TRAIT_AMBIGUOUS: f32 = 0.85;
const UFCS: f32 = 0.93;
const PROMOTED: f32 = 0.90;

#[repr(C)]
struct CallView {
    arena: *mut Arena,
    source: Name,
    module: Name,
    scope: *const c_void,
    registry: *const TypeRegistry,
    cargo: *const CargoManifest,
    site_start: *mut u32,
    site_end: *mut u32,
}

type FreeVisitor =
    unsafe extern "C" fn(*mut c_void, *const RegisteredFunc) -> bool;

unsafe extern "C" {
    fn cbm_rust_call_view(ctx: *mut c_void) -> CallView;
    fn cbm_rust_call_visit_free(
        registry: *const TypeRegistry,
        name: Name,
        data: *mut c_void,
        visitor: FreeVisitor,
    );
}

fn qualifier_is_type(path: &[u8], tail: usize) -> bool {
    if tail < 3 {
        return false;
    }
    let end = tail - 2;
    if path[end - 1] == b'>' {
        return true;
    }
    let prefix = &path[..end];
    let start = prefix
        .windows(2)
        .rposition(|segment| segment == b"::")
        .map_or(0, |index| index + 2);
    prefix.get(start).is_some_and(u8::is_ascii_uppercase)
}

struct Resolver {
    ctx: *mut c_void,
    view: CallView,
}

impl Resolver {
    /// # Safety
    /// The node and the context must borrow the same live source file.
    unsafe fn text(&self, node: Node<'_>) -> *mut c_char {
        // SAFETY: The node borrows the current source and arena.
        unsafe {
            cbm_node_text(
                self.view.arena.cast(),
                *node.as_raw(),
                self.view.source,
            )
        }
    }

    /// # Safety
    /// The names and arena must remain live through formatting.
    unsafe fn qualify(&self, parent: Name, name: Name) -> Name {
        // SAFETY: The formatted result belongs to the current arena.
        unsafe {
            cbm_arena_sprintf(
                self.view.arena,
                ffi_output::c_str(c"%s.%s"),
                parent,
                name,
            )
        }
    }

    /// # Safety
    /// The resolver must own its output buffers and the names must stay live.
    unsafe fn emit(
        &self,
        callee: Name,
        strategy: &CStr,
        confidence: f32,
        reason: Name,
    ) {
        // SAFETY: The C output hook copies the row while all inputs are live.
        unsafe {
            cbm_rust_emit_resolved(
                self.ctx,
                callee,
                ffi_output::c_str(strategy),
                confidence,
                reason,
            )
        };
    }

    /// # Safety
    /// The names must be live in the context that owns the output row.
    unsafe fn unresolved(&self, expression: Name, reason: &CStr) {
        // SAFETY: The output hook borrows the current node's arena and strings.
        unsafe {
            cbm_rust_emit_unresolved(
                self.ctx,
                expression,
                ffi_output::c_str(reason),
            )
        };
    }

    /// # Safety
    /// This site must belong to the source currently in the resolver context.
    unsafe fn range(&self, node: Node<'_>) -> Option<(u32, u32)> {
        let range = node.range();
        let (mut start, mut end) = (0, 0);
        // SAFETY: The range belongs to this node and both output slots are writable.
        unsafe {
            cbm_rust_map_source_range(
                self.ctx,
                range.start as u32,
                range.end as u32,
                &mut start,
                &mut end,
            )
            .then_some((start, end))
        }
    }

    /// # Safety
    /// The short name and the registered rows must stay live during the search.
    unsafe fn unique_free<F: FnMut(Name, Name) -> bool>(
        &self,
        name: Name,
        matches: F,
    ) -> Name {
        struct Search<F> {
            matches: F,
            first: Name,
            count: u8,
        }
        unsafe extern "C" fn visit<F: FnMut(Name, Name) -> bool>(
            state: *mut c_void,
            row: *const RegisteredFunc,
        ) -> bool {
            // SAFETY: C calls back synchronously with a live registry row.
            unsafe {
                let search = &mut *state.cast::<Search<F>>();
                let function = cbm_rust_expr_function(row);
                if function.receiver.is_null()
                    && !function.qualified.is_null()
                    && (search.matches)(function.qualified, function.short_name)
                {
                    search.count += 1;
                    if search.count == 1 {
                        search.first = function.qualified;
                    }
                }
                search.count < 2
            }
        }
        let mut search = Search {
            matches,
            first: null(),
            count: 0,
        };
        // SAFETY: The index calls the callback before the borrowed search drops.
        unsafe {
            cbm_rust_call_visit_free(
                self.view.registry,
                name,
                std::ptr::from_mut(&mut search).cast(),
                visit::<F>,
            );
        }
        if search.count == 1 {
            search.first
        } else {
            null()
        }
    }

    /// # Safety
    /// The value and the registry must borrow the same live context.
    unsafe fn callable(&self, node: Node<'_>) -> (Name, Name) {
        // SAFETY: All looked-up names and scopes are live in the native context.
        unsafe {
            let kind = node.kind().to_bytes();
            if !matches!(kind, b"identifier" | b"scoped_identifier") {
                return (null(), null());
            }
            let source = self.text(node);
            if source.is_null() || *source == 0 {
                return (null(), null());
            }
            if kind == b"identifier"
                && cbm_scope_contains(self.view.scope.cast(), source)
            {
                return (
                    cbm_scope_lookup_callable(self.view.scope.cast(), source),
                    source,
                );
            }
            let resolved = cbm_rust_statement_resolve_path(self.ctx, source);
            if resolved.is_null() {
                return (null(), source);
            }
            let mut function =
                cbm_registry_lookup_func(self.view.registry, resolved);
            if function.is_null() && !self.view.module.is_null() {
                function = cbm_registry_lookup_func(
                    self.view.registry,
                    self.qualify(self.view.module, resolved),
                );
            }
            if !function.is_null() {
                let function = cbm_rust_expr_function(function);
                if function.receiver.is_null() {
                    return (function.qualified, source);
                }
            }
            let path = CStr::from_ptr(resolved).to_bytes();
            let Some(dot) = path.iter().rposition(|&byte| byte == b'.') else {
                return (null(), source);
            };
            let found =
                self.unique_free(resolved.add(dot + 1), |qualified, _| {
                    let name = CStr::from_ptr(qualified).to_bytes();
                    name.strip_suffix(path).is_some_and(|prefix| {
                        prefix.is_empty() || prefix.ends_with(b".")
                    })
                });
            (found, source)
        }
    }

    /// # Safety
    /// The operand and returned name must belong to the live context.
    unsafe fn receiver_name(base: &TypeView, deref: bool) -> Name {
        // SAFETY: The view's name is borrowed from the live operand type.
        unsafe {
            match base.kind {
                NAMED | TEMPLATE => base.name,
                SLICE if !deref => ffi_output::c_str(c"core.slice"),
                BUILTIN if !base.name.is_null() => {
                    match CStr::from_ptr(base.name).to_bytes() {
                        b"str" => ffi_output::c_str(c"core.str"),
                        b"String" => ffi_output::c_str(c"alloc.string.String"),
                        name if !deref && is_primitive(name) => base.name,
                        _ => null(),
                    }
                }
                _ => null(),
            }
        }
    }

    /// # Safety
    /// Fields and registry lookups must borrow the resolver's source.
    unsafe fn method(&self, callee: Node<'_>) {
        // SAFETY: The receiver, registry and resolved output stay live for the cascade.
        unsafe {
            let (Some(value), Some(field)) =
                (callee.field(c"value"), callee.field(c"field"))
            else {
                return;
            };
            let name = self.text(field);
            if name.is_null() {
                return;
            }
            cbm_rust_path_strip_turbofish(name);
            let original = cbm_rust_body_eval(self.ctx, ffi_node(&value));
            let (mut recv, base) = dereference(original, true);
            let receiver = Self::receiver_name(&base, false);
            if receiver.is_null() {
                let text = self.text(value);
                let text = if text.is_null() {
                    ffi_output::c_str(c"?")
                } else {
                    text
                };
                self.unresolved(
                    self.qualify(text, name),
                    c"unknown_receiver_type",
                );
                return;
            }
            let mut impls = 0;
            let mut is_trait = false;
            let direct = cbm_rust_resolve_trait_method(
                self.ctx,
                self.view.registry,
                receiver,
                name,
                &mut impls,
                &mut is_trait,
            );
            if !direct.is_null() {
                let method = cbm_rust_expr_function(direct);
                let owner = cbm_registry_lookup_type(
                    self.view.registry,
                    method.receiver,
                );
                if method.flags & TRAIT_IMPL != 0
                    || (!owner.is_null()
                        && cbm_rust_dispatch_type(owner).is_trait)
                    || is_trait
                {
                    let confidence = if impls == 1 {
                        TRAIT_SOLE
                    } else {
                        TRAIT_AMBIGUOUS
                    };
                    self.emit(
                        method.qualified,
                        c"lsp_trait_dispatch",
                        confidence,
                        null(),
                    );
                } else {
                    self.emit(
                        method.qualified,
                        c"lsp_method_dispatch",
                        DIRECT,
                        null(),
                    );
                }
                return;
            }
            let local = cbm_rust_local_impl_method(
                self.ctx,
                self.view.arena,
                self.view.registry,
                self.view.module,
                receiver,
                name,
            );
            if !local.is_null() {
                self.emit(
                    cbm_rust_expr_function(local).qualified,
                    c"lsp_method_dispatch",
                    DIRECT,
                    null(),
                );
                return;
            }
            for _ in 0..8 {
                let next = cbm_rust_deref_step(
                    self.view.arena,
                    self.view.registry,
                    recv,
                );
                let (next, base) = dereference(next, true);
                let next_name = Self::receiver_name(&base, true);
                if next_name.is_null() {
                    break;
                }
                let method = cbm_rust_resolve_trait_method(
                    self.ctx,
                    self.view.registry,
                    next_name,
                    name,
                    null_mut(),
                    null_mut(),
                );
                if !method.is_null() {
                    self.emit(
                        cbm_rust_expr_function(method).qualified,
                        c"lsp_deref_dispatch",
                        PROMOTED,
                        null(),
                    );
                    return;
                }
                recv = next;
            }
            let tail = CStr::from_ptr(receiver)
                .to_bytes()
                .iter()
                .rposition(|&byte| byte == b'.')
                .map_or(receiver, |dot| receiver.add(dot + 1));
            let bound = cbm_rust_lookup_type_param_bound(self.ctx, tail);
            if !bound.is_null() {
                let method = cbm_rust_resolve_trait_method(
                    self.ctx,
                    self.view.registry,
                    bound,
                    name,
                    null_mut(),
                    null_mut(),
                );
                if !method.is_null() {
                    self.emit(
                        cbm_rust_expr_function(method).qualified,
                        c"lsp_bound_dispatch",
                        TRAIT_AMBIGUOUS,
                        null(),
                    );
                    return;
                }
            }
            let qualified = self.qualify(receiver, name);
            if cbm_rust_is_prelude_trait_method(name) {
                self.emit(
                    qualified,
                    c"lsp_prelude_trait",
                    TRAIT_AMBIGUOUS,
                    null(),
                );
            } else {
                self.unresolved(qualified, c"method_not_found");
            }
        }
    }

    /// # Safety
    /// The native registry and the qualified call name must remain live.
    unsafe fn ufcs(&self, qn: Name, dot: usize) -> bool {
        // SAFETY: The names and registered candidates all belong to the current registry.
        unsafe {
            let head = cbm_arena_strndup(self.view.arena.cast(), qn, dot);
            let short_name = qn.add(dot + 1);
            let interface = |name| {
                let row = cbm_registry_lookup_type(self.view.registry, name);
                !row.is_null() && cbm_rust_dispatch_type(row).is_trait
            };
            let mut trait_name = null();
            if interface(head) {
                trait_name = head;
            } else if !self.view.module.is_null() {
                let full = self.qualify(self.view.module, head);
                if interface(full) {
                    trait_name = full;
                }
            }
            if !trait_name.is_null() {
                let mut count = 0;
                let method = cbm_rust_find_sole_trait_impl(
                    self.ctx,
                    self.view.registry,
                    trait_name,
                    short_name,
                    &mut count,
                );
                if count == 1 {
                    let callee = if method.is_null() {
                        self.qualify(trait_name, short_name)
                    } else {
                        cbm_rust_expr_function(method).qualified
                    };
                    self.emit(callee, c"lsp_trait_ufcs", TRAIT_SOLE, null());
                }
                return true;
            }
            let mut method = cbm_registry_lookup_method_aliased(
                self.view.registry,
                head,
                short_name,
            );
            if method.is_null() && !self.view.module.is_null() {
                method = cbm_registry_lookup_method_aliased(
                    self.view.registry,
                    self.qualify(self.view.module, head),
                    short_name,
                );
            }
            if !method.is_null() {
                let strategy = if CStr::from_ptr(short_name) == c"new" {
                    c"lsp_constructor"
                } else {
                    c"lsp_ufcs"
                };
                self.emit(
                    cbm_rust_expr_function(method).qualified,
                    strategy,
                    UFCS,
                    null(),
                );
                return true;
            }
            let mut count = 0;
            let mut method = cbm_rust_resolve_trait_method(
                self.ctx,
                self.view.registry,
                head,
                short_name,
                &mut count,
                null_mut(),
            );
            if method.is_null() && !self.view.module.is_null() {
                let full = self.qualify(self.view.module, head);
                method = cbm_rust_resolve_trait_method(
                    self.ctx,
                    self.view.registry,
                    full,
                    short_name,
                    &mut count,
                    null_mut(),
                );
            }
            if !method.is_null() && count == 1 {
                self.emit(
                    cbm_rust_expr_function(method).qualified,
                    c"lsp_trait_ufcs",
                    TRAIT_SOLE,
                    null(),
                );
                return true;
            }
            false
        }
    }

    /// # Safety
    /// The original call path and all registry rows must stay live.
    unsafe fn free_fallback(&self, path: Name) -> bool {
        // SAFETY: The original path is a terminated string borrowed from the native arena.
        unsafe {
            let bytes = CStr::from_ptr(path).to_bytes();
            let tail = bytes
                .iter()
                .rposition(|&byte| byte == b':')
                .filter(|&last| last > 0 && bytes[last - 1] == b':')
                .map_or(0, |last| last + 1);
            if tail == bytes.len() || qualifier_is_type(bytes, tail) {
                return false;
            }
            let short_name = path.add(tail);
            let matches_short_name = |name: Name| {
                !name.is_null()
                    && CStr::from_ptr(name).to_bytes() == &bytes[tail..]
            };
            if !self.view.cargo.is_null()
                && let Some(split) = bytes
                    .windows(2)
                    .position(|token| token == b"::")
                    .filter(|&split| split > 0)
            {
                let head =
                    cbm_arena_strndup(self.view.arena.cast(), path, split);
                if !head.is_null()
                    && !cbm_cargo_find_member(self.view.cargo, head).is_null()
                {
                    let needle = cbm_arena_sprintf(
                        self.view.arena,
                        ffi_output::c_str(c".%s."),
                        head,
                    );
                    if !needle.is_null() {
                        let needle = CStr::from_ptr(needle).to_bytes();
                        let found = self.unique_free(short_name, |qn, short| {
                            matches_short_name(short)
                                && CStr::from_ptr(qn)
                                    .to_bytes()
                                    .windows(needle.len())
                                    .any(|part| part == needle)
                        });
                        if !found.is_null() {
                            self.emit(found, c"lsp_cross_crate", DIRECT, null());
                            return true;
                        }
                    }
                }
            }
            if !self.view.module.is_null() {
                let module = CStr::from_ptr(self.view.module).to_bytes();
                let first = module
                    .split(|&byte| byte == b'.')
                    .next()
                    .unwrap_or_default();
                let found = self.unique_free(short_name, |qn, short| {
                    matches_short_name(short)
                        && CStr::from_ptr(qn).to_bytes().starts_with(first)
                });
                if !found.is_null() {
                    self.emit(found, c"lsp_short_name_unique", PROMOTED, null());
                    return true;
                }
            }
            false
        }
    }

    /// # Safety
    /// The callee node and registry must stay live through lookup and emission.
    unsafe fn direct(&self, callee: Node<'_>) {
        // SAFETY: Each lookup borrows native arena strings or a live registry row.
        unsafe {
            let path = self.text(callee);
            if path.is_null() {
                return;
            }
            cbm_rust_path_strip_turbofish(path);
            if callee.kind() == c"identifier" {
                let target =
                    cbm_scope_lookup_callable(self.view.scope.cast(), path);
                if !target.is_null() {
                    self.emit(target, c"lsp_callable_alias", DIRECT, path);
                    return;
                }
                if cbm_scope_contains(self.view.scope.cast(), path) {
                    return;
                }
            }
            let qn = cbm_rust_statement_resolve_path(self.ctx, path);
            if qn.is_null() {
                return;
            }
            if !cbm_registry_lookup_func(self.view.registry, qn).is_null() {
                self.emit(qn, c"lsp_direct", DIRECT, null());
                return;
            }
            if let Some(dot) = CStr::from_ptr(qn)
                .to_bytes()
                .iter()
                .rposition(|&byte| byte == b'.')
            {
                if self.ufcs(qn, dot) {
                    return;
                }
            } else if !self.view.module.is_null() {
                let full = self.qualify(self.view.module, qn);
                if !cbm_registry_lookup_func(self.view.registry, full).is_null()
                {
                    self.emit(full, c"lsp_direct", DIRECT, null());
                    return;
                }
            }
            if !self.free_fallback(path) {
                self.unresolved(qn, c"function_not_in_registry");
            }
        }
    }

    /// # Safety
    /// The call tree, registry and mutable output state belong to the same file.
    unsafe fn call(&self, call: Node<'_>) {
        // SAFETY: All spans and names remain valid until the output row is published.
        unsafe {
            let Some(mut callee) = call.field(c"function") else {
                return;
            };
            if let Some(args) = call.field(c"arguments") {
                for arg in args.named_children() {
                    let (target, source) = self.callable(arg);
                    if !target.is_null()
                        && let Some((start, end)) = self.range(arg)
                    {
                        cbm_rust_emit_reference(
                            self.ctx, target, source, start, end, DIRECT,
                        );
                    }
                }
            }
            if callee.kind() == c"generic_function" {
                callee = callee.field(c"function").unwrap_or(callee);
            }
            match callee.kind().to_bytes() {
                b"field_expression" => self.method(callee),
                b"identifier" | b"scoped_identifier" => self.direct(callee),
                b"generic_function" => {
                    self.direct(callee.field(c"function").unwrap_or(callee))
                }
                _ => {}
            }
        }
    }
}

/// # Safety
/// The context and invocation belong to the same live source file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_resolve_call(ctx: *mut c_void, node: &RawNode) {
    if ctx.is_null() || node.is_null() {
        return;
    }
    // SAFETY: The context lends live state and the node borrows its native tree.
    unsafe {
        let resolver = Resolver {
            ctx,
            view: cbm_rust_call_view(ctx),
        };
        let call = Node::from_root(node);
        let saved = (*resolver.view.site_start, *resolver.view.site_end);
        let (start, end) = resolver.range(call).unwrap_or_default();
        ffi_output::write(resolver.view.site_start, start);
        ffi_output::write(resolver.view.site_end, end);
        resolver.call(call);
        ffi_output::write(resolver.view.site_start, saved.0);
        ffi_output::write(resolver.view.site_end, saved.1);
    }
}

/// # Safety
/// The native context and node must borrow the same live source file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_resolve_callable(
    ctx: *mut c_void,
    node: &RawNode,
) -> Name {
    if ctx.is_null() || node.is_null() {
        return null();
    }
    // SAFETY: The caller lends the context and its borrowed callable expression.
    unsafe {
        Resolver {
            ctx,
            view: cbm_rust_call_view(ctx),
        }
        .callable(Node::from_root(node))
        .0
    }
}
