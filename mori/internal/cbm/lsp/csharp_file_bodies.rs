//! Collect C# imports and dispatch file bodies with their enclosing state.

use std::ffi::{c_int, c_void};
use std::{mem, ptr};

use crate::csharp_body_bindings::{
    cbm_cs_bind_parameters, cbm_cs_walk_calls, child_kind,
};
use crate::csharp_expression_types::{cbm_cs_expression_view, cbm_cs_node_text};
use crate::csharp_type_names::{
    CSharpContext, Name, cbm_cs_normalize_name, cbm_cs_resolve_type_name,
    cbm_cs_strip_generic_args,
};
use crate::go_eval::native::Type;
use crate::java_statement::cbm_scope_push;
use crate::native_scope::Scope;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc, cbm_arena_sprintf,
    cbm_arena_strdup, cbm_registry_lookup_type,
};
use crate::ts_type_text::ffi::cbm_type_type_param;

const USING_NAMESPACE: c_int = 0;
const USING_STATIC: c_int = 1;
const USING_ALIAS: c_int = 2;

#[derive(Clone, Copy)]
#[repr(C)]
struct BodyState {
    scope: *mut Scope,
    class: Name,
    base: Name,
    interfaces: *const Name,
    function: Name,
    params: *const Name,
    args: *const Type,
    param_count: c_int,
    debug: bool,
}

unsafe extern "C" {
    fn cbm_cs_body_state(ctx: *const CSharpContext) -> BodyState;
    fn cbm_cs_apply_body_state(ctx: *mut CSharpContext, state: &BodyState);
    fn cbm_cs_type_is_interface(row: *const RegisteredType) -> bool;
    fn cs_namespace_push(ctx: *mut CSharpContext, namespace: Name);
    fn cs_namespace_pop(ctx: *mut CSharpContext);
    fn cbm_cs_add_using_scoped(
        ctx: *mut CSharpContext,
        kind: c_int,
        local: Name,
        target: Name,
        global: bool,
        in_namespace: bool,
    );
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

fn type_declaration(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"class_declaration"
            | b"struct_declaration"
            | b"record_declaration"
            | b"interface_declaration"
            | b"enum_declaration"
    )
}

fn body_declaration(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"method_declaration"
            | b"constructor_declaration"
            | b"destructor_declaration"
            | b"operator_declaration"
            | b"conversion_operator_declaration"
            | b"indexer_declaration"
            | b"property_declaration"
            | b"event_declaration"
    )
}

pub(crate) fn copy_into_arena<T: Copy>(
    arena: *mut Arena,
    values: &[T],
) -> Option<*const T> {
    let bytes = mem::size_of_val(values);
    // SAFETY: The caller lends a live arena. The initialized array is lent back to C.
    unsafe {
        let out = cbm_arena_alloc(arena, bytes).cast::<T>();
        if out.is_null() {
            return None;
        }
        ptr::copy_nonoverlapping(values.as_ptr(), out, values.len());
        cbm_ffi_mark_written(out.cast(), bytes);
        Some(out)
    }
}

struct FileBodies {
    ctx: *mut CSharpContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: Name,
}

// A file walk borrows the native context and the parsed tree.
impl FileBodies {
    unsafe fn new(ctx: *mut CSharpContext) -> Self {
        let view = unsafe { cbm_cs_expression_view(ctx) };
        Self {
            ctx,
            arena: view.arena,
            registry: view.registry,
            module: view.module,
        }
    }

    fn text(&self, node: Option<BorrowedNode<'_>>) -> Name {
        node.map_or(ptr::null(), |node| unsafe {
            cbm_cs_node_text(self.ctx, node.as_raw())
        })
    }

    fn qualify(&self, prefix: Name, short: Name) -> Name {
        unsafe {
            if prefix.is_null() {
                cbm_arena_strdup(self.arena, short)
            } else {
                cbm_arena_sprintf(self.arena, c"%s.%s".as_ptr(), prefix, short)
            }
        }
    }

    fn state(&self) -> BodyState {
        unsafe { cbm_cs_body_state(self.ctx) }
    }

    fn apply(&self, state: &BodyState) {
        unsafe { cbm_cs_apply_body_state(self.ctx, state) };
    }

    fn body(&self, node: BorrowedNode<'_>) {
        unsafe { cbm_cs_walk_calls(self.ctx, node.as_raw()) };
    }

    fn bind(&self, list: Option<BorrowedNode<'_>>) {
        if let Some(list) = list {
            unsafe { cbm_cs_bind_parameters(self.ctx, list.as_raw()) };
        }
    }

    fn with_params(&self, node: BorrowedNode<'_>, state: &mut BodyState) {
        let Some(list) = node
            .field(c"type_parameters")
            .or_else(|| child_kind(node, c"type_parameter_list"))
        else {
            return;
        };
        let mut names: Vec<Name> = list
            .named_children()
            .filter(|child| child.kind() == c"type_parameter")
            .map(|child| self.text(child.named_children().next()))
            .filter(|name| !name.is_null())
            .collect();
        if names.is_empty() {
            return;
        }
        let count = names.len();
        names.push(ptr::null());
        let Some(param_names) = copy_into_arena(self.arena, &names) else {
            return;
        };
        let mut args: Vec<Type> = names[..count]
            .iter()
            .map(|&parameter| unsafe {
                cbm_type_type_param(self.arena.cast(), parameter)
            })
            .collect();
        args.push(ptr::null());
        if let Some(param_args) = copy_into_arena(self.arena, &args) {
            state.params = param_names;
            state.args = param_args;
            state.param_count = count as c_int;
        }
    }

    fn with_parents(&self, node: BorrowedNode<'_>, state: &mut BodyState) {
        let Some(parents) = child_kind(node, c"base_list") else {
            return;
        };
        let mut interfaces = Vec::new();
        for parent in parents.named_children() {
            let raw = self.text(Some(parent));
            if raw.is_null() {
                continue;
            }
            unsafe {
                let bare = cbm_cs_strip_generic_args(self.arena, raw);
                let qualified = cbm_cs_resolve_type_name(
                    self.ctx,
                    if bare.is_null() { raw } else { bare },
                );
                if qualified.is_null() {
                    continue;
                }
                let row = cbm_registry_lookup_type(self.registry, qualified);
                let interface = !row.is_null() && cbm_cs_type_is_interface(row);
                if interface || !state.base.is_null() {
                    interfaces.push(qualified);
                } else {
                    state.base = qualified;
                }
            }
        }
        interfaces.push(ptr::null());
        if let Some(interfaces) = copy_into_arena(self.arena, &interfaces) {
            state.interfaces = interfaces;
        }
    }

    fn declaration(&self, node: BorrowedNode<'_>) {
        let saved = self.state();
        let Some(name) = node.field(c"name") else {
            if saved.debug {
                eprintln!("[cs_lsp] type decl missing name");
            }
            return;
        };
        let name = self.text(Some(name));
        if name.is_null() {
            return;
        }
        let mut state = saved;
        state.class = self.qualify(self.module, name);
        self.with_params(node, &mut state);
        self.apply(&state);
        self.with_parents(node, &mut state);
        self.apply(&state);

        if node.kind() != c"enum_declaration" {
            if let Some(body) = node
                .field(c"body")
                .or_else(|| child_kind(node, c"declaration_list"))
            {
                for child in body.named_children() {
                    let kind = child.kind().to_bytes();
                    if body_declaration(kind) {
                        self.function(child);
                    } else if type_declaration(kind) {
                        self.declaration(child);
                    }
                }
            }
            if let Some(primary) = child_kind(node, c"parameter_list") {
                unsafe {
                    state.scope =
                        cbm_scope_push(self.arena, state.scope.cast()).cast();
                    state.function = cbm_arena_sprintf(
                        self.arena,
                        c"%s..ctor".as_ptr(),
                        state.class,
                    );
                }
                self.apply(&state);
                self.bind(Some(primary));
            }
        }
        self.apply(&saved);
    }

    fn function(&self, node: BorrowedNode<'_>) {
        let saved = self.state();
        let kind = node.kind().to_bytes();
        let mut state = saved;
        state.scope =
            unsafe { cbm_scope_push(self.arena, state.scope.cast()).cast() };
        let short = match kind {
            b"method_declaration"
            | b"local_function_statement"
            | b"property_declaration" => self.text(node.field(c"name")),
            b"constructor_declaration" => c".ctor".as_ptr(),
            b"destructor_declaration" => c".dtor".as_ptr(),
            b"indexer_declaration" => c"this[]".as_ptr(),
            b"operator_declaration" | b"conversion_operator_declaration" => {
                self.text(node.field(c"operator"))
            }
            _ => ptr::null(),
        };
        if !short.is_null() {
            let prefix = if state.class.is_null() {
                self.module
            } else {
                state.class
            };
            state.function = self.qualify(prefix, short);
        }
        let method =
            matches!(kind, b"method_declaration" | b"local_function_statement");
        if method {
            self.with_params(node, &mut state);
        }
        self.apply(&state);
        let parameters = match kind {
            b"method_declaration" | b"local_function_statement" => node
                .field(c"parameters")
                .or_else(|| child_kind(node, c"parameter_list")),
            b"indexer_declaration" => {
                child_kind(node, c"bracketed_parameter_list")
            }
            b"constructor_declaration"
            | b"operator_declaration"
            | b"conversion_operator_declaration" => {
                child_kind(node, c"parameter_list")
            }
            _ => None,
        };
        self.bind(parameters);
        if let Some(body) =
            node.field(c"body").or_else(|| arrow_expression(node))
        {
            self.body(body);
        }
        if matches!(kind, b"property_declaration" | b"indexer_declaration")
            && let Some(list) = child_kind(node, c"accessor_list")
        {
            for accessor in list
                .named_children()
                .filter(|node| node.kind() == c"accessor_declaration")
            {
                let body = accessor
                    .field(c"body")
                    .or_else(|| child_kind(accessor, c"block"))
                    .or_else(|| arrow_expression(accessor));
                if let Some(body) = body {
                    self.body(body);
                }
            }
        }
        self.apply(&saved);
    }

    fn using(&self, node: BorrowedNode<'_>, in_namespace: bool) {
        let mut global = false;
        let mut static_import = false;
        let mut seen_equals = false;
        let mut alias = node.field(c"alias").is_some();
        let mut local = self.text(node.field(c"alias"));
        let (mut before, mut after) = (None, None);
        for child in node.children() {
            match child.kind().to_bytes() {
                b"global" => global = true,
                b"static" => static_import = true,
                b"=" => seen_equals = true,
                _ if !child.is_named() => {}
                b"name_equals" => {
                    alias = true;
                    if let Some(leaf) = child.named_children().next() {
                        local = self.text(Some(leaf));
                    }
                }
                _ if seen_equals => {
                    after.get_or_insert(child);
                }
                _ => {
                    before.get_or_insert(child);
                }
            }
        }
        let target = match (before, after) {
            (Some(before), Some(after)) => {
                alias = true;
                if local.is_null() {
                    local = self.text(Some(before));
                }
                Some(after)
            }
            _ => before,
        };
        unsafe {
            let target = cbm_cs_normalize_name(self.arena, self.text(target));
            if !target.is_null() {
                let kind = if alias {
                    USING_ALIAS
                } else if static_import {
                    USING_STATIC
                } else {
                    USING_NAMESPACE
                };
                let local = if alias && !local.is_null() {
                    local
                } else {
                    c"".as_ptr()
                };
                cbm_cs_add_using_scoped(
                    self.ctx,
                    kind,
                    local,
                    target,
                    global,
                    in_namespace,
                );
            }
        }
    }

    fn collect_imports(&self, root: BorrowedNode<'_>) {
        let mut pending = vec![(root, false)];
        while let Some((node, in_namespace)) = pending.pop() {
            let kind = node.kind().to_bytes();
            if kind == b"using_directive" {
                self.using(node, in_namespace);
            }
            let mut child_in_namespace = in_namespace
                || matches!(
                    kind,
                    b"namespace_declaration"
                        | b"file_scoped_namespace_declaration"
                );
            for child in node.children() {
                let kind = child.kind().to_bytes();
                if matches!(
                    kind,
                    b"method_declaration"
                        | b"constructor_declaration"
                        | b"block"
                ) {
                    continue;
                }
                if pending.try_reserve(1).is_err() {
                    return;
                }
                pending.push((child, child_in_namespace));
                if kind == b"file_scoped_namespace_declaration" {
                    child_in_namespace = true;
                }
            }
        }
    }

    fn namespace(&self, node: BorrowedNode<'_>, file_scoped: bool) {
        let raw = self.text(node.field(c"name"));
        if raw.is_null() {
            return;
        }
        unsafe {
            cs_namespace_push(self.ctx, cbm_cs_normalize_name(self.arena, raw))
        };
        if file_scoped {
            return;
        }
        if let Some(body) = node
            .field(c"body")
            .or_else(|| child_kind(node, c"declaration_list"))
        {
            for child in body.named_children() {
                match child.kind().to_bytes() {
                    b"namespace_declaration" => self.namespace(child, false),
                    b"file_scoped_namespace_declaration" => {
                        self.namespace(child, true)
                    }
                    kind if type_declaration(kind) => self.declaration(child),
                    _ => {}
                }
            }
        }
        unsafe { cs_namespace_pop(self.ctx) };
    }

    fn process_file(&self, root: BorrowedNode<'_>) {
        self.collect_imports(root);
        let mut file_scoped = false;
        for child in root.children().filter(|child| child.is_named()) {
            match child.kind().to_bytes() {
                b"file_scoped_namespace_declaration" => {
                    self.namespace(child, true);
                    file_scoped = true;
                }
                b"namespace_declaration" => self.namespace(child, false),
                kind if type_declaration(kind) => self.declaration(child),
                b"global_statement"
                | b"expression_statement"
                | b"if_statement"
                | b"for_statement"
                | b"foreach_statement"
                | b"for_each_statement"
                | b"while_statement"
                | b"local_declaration_statement"
                | b"return_statement" => {
                    let saved = self.state();
                    if saved.function.is_null() && !self.module.is_null() {
                        let mut state = saved;
                        state.function = self.module;
                        self.apply(&state);
                    }
                    self.body(child);
                    self.apply(&saved);
                }
                _ => {}
            }
        }
        if file_scoped {
            unsafe { cs_namespace_pop(self.ctx) };
        }
    }
}

fn arrow_expression(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    child_kind(node, c"arrow_expression_clause")
        .and_then(|arrow| arrow.named_children().next())
}

/// C lends a live context and the root of its file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_process_file(
    ctx: *mut CSharpContext,
    root: &RawNode,
) {
    if !root.is_null() {
        unsafe {
            FileBodies::new(ctx).process_file(BorrowedNode::from_root(root))
        };
    }
}

/// C lends a live context and the root of its file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_cs_collect_imports(
    ctx: *mut CSharpContext,
    root: &RawNode,
) {
    if !root.is_null() {
        unsafe {
            FileBodies::new(ctx).collect_imports(BorrowedNode::from_root(root))
        };
    }
}
