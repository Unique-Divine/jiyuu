//! Select C# invocation, constructor, and method-group targets.

use std::ffi::{CStr, c_void};
use std::ptr;

use crate::csharp_body_bindings::callable_value;
use crate::csharp_expression_types::{
    ExpressionView, cbm_cs_eval_expr_type, cbm_cs_expression_view,
    cbm_cs_node_text, cbm_cs_parse_type_node, cbm_cs_unwrap_nullable,
    member_parts, type_name,
};
use crate::csharp_member_lookup::{
    cbm_cs_lookup_extension, cbm_cs_lookup_method,
    cbm_cs_lookup_using_static_method, cbm_cs_method_qn,
};
use crate::csharp_type_names::{
    CSharpContext, Name, cbm_cs_is_guessed_type, cbm_cs_resolve_type_name,
    cbm_cs_strip_generic_args, cs_namespace_qn, equal_copy_has_method, name,
    name_parts, type_name_is_visible,
};
use crate::native_scope::{cbm_scope_contains, cbm_scope_lookup_callable};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, TypeRegistry, cbm_arena_sprintf, cbm_registry_lookup_func,
    cbm_registry_lookup_type,
};

pub(crate) type FreeFunctionVisitor =
    unsafe extern "C" fn(*mut c_void, Name) -> bool;

unsafe extern "C" {
    fn cbm_cs_method_receiver(method: *const RegisteredFunc) -> Name;
    pub(crate) fn cbm_cs_visit_free_functions(
        registry: *const TypeRegistry,
        name: Name,
        visit: FreeFunctionVisitor,
        data: *mut c_void,
    );
    fn cbm_cs_emit_call_site(
        ctx: *mut CSharpContext,
        node: &RawNode,
        callee: Name,
        strategy: Name,
        confidence: f32,
        reason: Name,
        reference: bool,
    );
    fn cbm_cs_retarget_call(
        ctx: *mut CSharpContext,
        node: &RawNode,
        source: Name,
        target: Name,
    );
}

struct FreeFunctions<'a> {
    module: &'a [u8],
    best: Option<(usize, Name)>,
}

unsafe extern "C" fn visit_free_function(
    data: *mut c_void,
    qualified: Name,
) -> bool {
    // SAFETY: The synchronous C iterator lends its names and the search context.
    unsafe {
        let search = &mut *data.cast::<FreeFunctions<'_>>();
        let score = name(qualified).map_or(0, |qualified| {
            search
                .module
                .iter()
                .zip(qualified.to_bytes())
                .take_while(|(module, qn)| *module == *qn)
                .filter(|(module, _)| **module == b'.')
                .count()
        });
        if search.best.is_none_or(|(best, _)| score > best) {
            search.best = Some((score, qualified));
        }
        true
    }
}

struct Calls {
    ctx: *mut CSharpContext,
    view: ExpressionView,
}

// The entry points lend the context, the tree, and the native registry rows.
impl Calls {
    fn join(&self, owner: Name, method: Name) -> Name {
        unsafe {
            cbm_arena_sprintf(self.view.arena, c"%s.%s".as_ptr(), owner, method)
        }
    }

    fn emit(
        &self,
        site: BorrowedNode<'_>,
        target: Name,
        strategy: &CStr,
        confidence: f32,
    ) {
        unsafe {
            cbm_cs_emit_call_site(
                self.ctx,
                site.as_raw(),
                target,
                strategy.as_ptr(),
                confidence,
                ptr::null(),
                false,
            );
        }
    }

    /// Without a way to choose between two copies of a type, a method that both
    /// have can be the wrong one. So can one of a type that only its short name
    /// led to. The call then lies below the floor for typed calls, and the lookup
    /// by name decides.
    fn typed_confidence(
        &self,
        receiver: Name,
        row: *const RegisteredFunc,
        method: Name,
    ) -> f32 {
        // SAFETY: The registry owns the row and its receiver's name.
        let undecided = unsafe {
            cbm_cs_is_guessed_type(self.ctx, receiver)
                || equal_copy_has_method(
                    self.ctx,
                    cbm_cs_method_receiver(row),
                    method,
                )
        };
        if undecided { 0.55 } else { 0.95 }
    }

    fn member(&self, call: BorrowedNode<'_>, function: BorrowedNode<'_>) {
        unsafe {
            let (receiver, method) = member_parts(function);
            let Some(method) = method else {
                return;
            };
            let bare = cbm_cs_strip_generic_args(
                self.view.arena,
                cbm_cs_node_text(self.ctx, method.as_raw()),
            );
            if bare.is_null() {
                return;
            }
            let Some(receiver) = receiver else {
                return;
            };
            let raw = cbm_cs_node_text(self.ctx, receiver.as_raw());
            let qualified = cbm_cs_resolve_type_name(self.ctx, raw);
            if !cbm_registry_lookup_type(self.view.registry, qualified).is_null()
            {
                let row = cbm_cs_lookup_method(self.ctx, qualified, bare);
                if row.is_null() {
                    self.emit(
                        call,
                        self.join(qualified, bare),
                        c"cs_static_typed_unindexed",
                        0.55,
                    );
                } else {
                    self.emit(
                        call,
                        cbm_cs_method_qn(row),
                        c"cs_static_typed",
                        self.typed_confidence(qualified, row, bare),
                    );
                }
                return;
            }
            let ty = cbm_cs_unwrap_nullable(cbm_cs_eval_expr_type(
                self.ctx,
                receiver.as_raw(),
            ));
            let qualified = type_name(ty);
            let Some(receiver) = name(qualified) else {
                return;
            };
            let row = cbm_cs_lookup_method(self.ctx, qualified, bare);
            if !row.is_null() {
                let strategy =
                    if name(cbm_cs_method_receiver(row)) == Some(receiver) {
                        c"cs_method_typed"
                    } else {
                        c"cs_method_inherited"
                    };
                self.emit(
                    call,
                    cbm_cs_method_qn(row),
                    strategy,
                    self.typed_confidence(qualified, row, bare),
                );
                return;
            }
            let extension = cbm_cs_lookup_extension(self.ctx, qualified, bare);
            if !extension.is_null() {
                self.emit(
                    call,
                    cbm_cs_method_qn(extension),
                    c"cs_extension_method",
                    0.90,
                );
                return;
            }
            self.emit(
                call,
                self.join(qualified, bare),
                c"cs_method_typed_unindexed",
                0.55,
            );
        }
    }

    fn bare(&self, call: BorrowedNode<'_>, function: BorrowedNode<'_>) {
        unsafe {
            let bare = cbm_cs_strip_generic_args(
                self.view.arena,
                cbm_cs_node_text(self.ctx, function.as_raw()),
            );
            let Some(method) = name(bare) else {
                return;
            };
            if cbm_scope_contains(self.view.scope, bare) {
                let target = cbm_scope_lookup_callable(self.view.scope, bare);
                if !target.is_null() {
                    cbm_cs_emit_call_site(
                        self.ctx,
                        call.as_raw(),
                        target,
                        c"lsp_callable_alias".as_ptr(),
                        0.98,
                        bare,
                        false,
                    );
                    cbm_cs_retarget_call(self.ctx, call.as_raw(), bare, target);
                }
                return;
            }
            let class = self.view.enclosing_class;
            let member = cbm_cs_lookup_method(self.ctx, class, bare);
            if !member.is_null() {
                let (strategy, confidence) =
                    if name(cbm_cs_method_receiver(member)) == name(class) {
                        (c"cs_self_method", 0.95)
                    } else {
                        (c"cs_inherited_method", 0.92)
                    };
                self.emit(call, cbm_cs_method_qn(member), strategy, confidence);
                return;
            }
            let inherited =
                cbm_cs_lookup_method(self.ctx, self.view.enclosing_base, bare);
            if !inherited.is_null() {
                self.emit(
                    call,
                    cbm_cs_method_qn(inherited),
                    c"cs_inherited_method",
                    0.92,
                );
                return;
            }
            let mut ambiguous = false;
            let imported = cbm_cs_lookup_using_static_method(
                self.ctx,
                bare,
                &mut ambiguous,
            );
            if ambiguous {
                return;
            }
            if !imported.is_null() {
                self.emit(
                    call,
                    cbm_cs_method_qn(imported),
                    c"cs_using_static",
                    0.90,
                );
                return;
            }
            let namespace = cs_namespace_qn(self.ctx);
            if name(namespace).is_some_and(|namespace| !namespace.is_empty()) {
                let row = cbm_registry_lookup_func(
                    self.view.registry,
                    self.join(namespace, bare),
                );
                if !row.is_null() {
                    self.emit(
                        call,
                        cbm_cs_method_qn(row),
                        c"cs_namespace_func",
                        0.92,
                    );
                    return;
                }
            }
            if !self.view.registry.is_null() {
                let mut search = FreeFunctions {
                    module: name(self.view.module).unwrap_or(c"").to_bytes(),
                    best: None,
                };
                cbm_cs_visit_free_functions(
                    self.view.registry,
                    method.as_ptr(),
                    visit_free_function,
                    (&raw mut search).cast(),
                );
                if let Some((_, qualified)) = search.best {
                    self.emit(call, qualified, c"cs_free_func_fallback", 0.65);
                }
            }
        }
    }

    fn arguments(&self, call: BorrowedNode<'_>) {
        let Some(arguments) = call.field(c"arguments").or_else(|| {
            call.indexed_children()
                .find(|child| child.kind() == c"argument_list")
        }) else {
            return;
        };
        for argument in arguments
            .indexed_children()
            .filter(|child| child.kind() == c"argument")
        {
            let Some(value) = argument
                .field(c"expression")
                .or_else(|| argument.field(c"value"))
                .or_else(|| {
                    argument
                        .indexed_children()
                        .rev()
                        .find(|child| child.is_named())
                })
            else {
                continue;
            };
            // SAFETY: The context and argument borrow the same source tree.
            unsafe {
                if let Some((target, leaf)) = callable_value(self.ctx, value) {
                    let reason = cbm_cs_node_text(self.ctx, leaf.as_raw());
                    cbm_cs_emit_call_site(
                        self.ctx,
                        leaf.as_raw(),
                        target,
                        c"lsp_callable_value_reference".as_ptr(),
                        0.95,
                        reason,
                        true,
                    );
                }
            }
        }
    }
}

/// The context and invocation node must refer to the same source tree.
pub(crate) unsafe fn cbm_cs_resolve_invocation(
    ctx: *mut CSharpContext,
    call: &RawNode,
) {
    unsafe {
        let call = BorrowedNode::from_root(call);
        let resolver = Calls {
            ctx,
            view: cbm_cs_expression_view(ctx),
        };
        if let Some(function) = call.field(c"function").or_else(|| {
            call.named_children()
                .find(|child| child.kind() != c"argument_list")
        }) {
            match function.kind().to_bytes() {
                b"member_access_expression"
                | b"conditional_access_expression" => {
                    resolver.member(call, function)
                }
                b"identifier" | b"generic_name" => resolver.bare(call, function),
                _ => {}
            }
        }
        resolver.arguments(call);
    }
}

/// The context and object creation node must refer to the same source tree.
pub(crate) unsafe fn cbm_cs_resolve_object_creation(
    ctx: *mut CSharpContext,
    call: &RawNode,
) {
    unsafe {
        let call = BorrowedNode::from_root(call);
        let Some(node) = call.field(c"type") else {
            return;
        };
        let Some(qualified) =
            name(type_name(cbm_cs_parse_type_node(ctx, node.as_raw())))
        else {
            return;
        };
        let (_, short) = name_parts(qualified);
        let constructor =
            cbm_cs_lookup_method(ctx, qualified.as_ptr(), short.as_ptr());
        let resolver = Calls {
            ctx,
            view: cbm_cs_expression_view(ctx),
        };
        let target = if constructor.is_null() {
            qualified.as_ptr()
        } else {
            cbm_cs_method_qn(constructor)
        };
        // A type this registry lacks is often declared in another file, and a
        // type the file cannot see was picked by its short name alone. Both rows
        // stay below the join floor. A confident row for the first would conflict
        // with the cross-file row for the same call, and both would be dropped.
        let (strategy, confidence) = if cbm_registry_lookup_type(
            resolver.view.registry,
            qualified.as_ptr(),
        )
        .is_null()
        {
            (c"cs_ctor_unindexed", 0.55)
        } else if !type_name_is_visible(
            ctx,
            cbm_cs_node_text(ctx, node.as_raw()),
        ) {
            (c"cs_ctor_short_name", 0.55)
        } else if constructor.is_null() {
            (c"cs_ctor_synthetic", 0.85)
        } else {
            (c"cs_ctor", 0.95)
        };
        resolver.emit(call, target, strategy, confidence);
    }
}
