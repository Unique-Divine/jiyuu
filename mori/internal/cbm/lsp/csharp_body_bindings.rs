//! Resolve C# callable values and bind names while walking file bodies.

use std::ffi::{CStr, c_void};
use std::ptr;

use crate::csharp_call_dispatch::{
    cbm_cs_resolve_invocation, cbm_cs_resolve_object_creation,
    cbm_cs_visit_free_functions,
};
use crate::csharp_expression_types::{
    ExpressionView, cbm_cs_eval_expr_type, cbm_cs_expression_view,
    cbm_cs_node_text, cbm_cs_parse_type_node, cbm_cs_unwrap_nullable, type_name,
};
use crate::csharp_member_lookup::{
    cbm_cs_lookup_extension, cbm_cs_lookup_method,
    cbm_cs_lookup_using_static_method, cbm_cs_method_qn,
};
use crate::csharp_type_names::{
    CSharpContext, Name, cbm_cs_resolve_type_name, cbm_cs_strip_generic_args,
    cs_namespace_qn, name,
};
use crate::go_eval::native::{Type, cbm_type_unknown, view_template};
use crate::java_statement::{cbm_scope_bind, cbm_scope_push};
use crate::native_scope::{
    Scope, cbm_scope_contains, cbm_scope_lookup_callable,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    cbm_arena_sprintf, cbm_registry_lookup_func, cbm_registry_lookup_type,
};

unsafe extern "C" {
    fn cbm_cs_set_scope(ctx: *mut CSharpContext, scope: *mut Scope);
    fn cbm_scope_bind_callable(
        scope: *mut c_void,
        name: Name,
        ty: Type,
        target: Name,
    );
    fn cbm_scope_update_callable(
        scope: *mut c_void,
        name: Name,
        target: Name,
    ) -> bool;
}

struct UniqueFunction<'a> {
    short: &'a CStr,
    target: Option<&'a CStr>,
    ambiguous: bool,
}

unsafe extern "C" fn visit_unique(
    data: *mut c_void,
    qualified: Name,
    short: Name,
    receiver: Name,
) -> bool {
    // SAFETY: The native iterator borrows the search state and registry rows.
    unsafe {
        let search = &mut *data.cast::<UniqueFunction<'_>>();
        if !receiver.is_null() || name(short) != Some(search.short) {
            return true;
        }
        let candidate = name(qualified);
        if search.target.is_some() && search.target != candidate {
            search.ambiguous = true;
            return false;
        }
        search.target = candidate;
        true
    }
}

fn callable_leaf(node: BorrowedNode<'_>) -> BorrowedNode<'_> {
    if node.kind() == c"generic_name" {
        node.field(c"name")
            .or_else(|| {
                node.named_children()
                    .find(|child| child.kind() == c"identifier")
            })
            .unwrap_or(node)
    } else {
        node
    }
}

pub(crate) fn child_kind<'tree>(
    node: BorrowedNode<'tree>,
    kind: &CStr,
) -> Option<BorrowedNode<'tree>> {
    node.indexed_children().find(|child| child.kind() == kind)
}

struct Bindings {
    ctx: *mut CSharpContext,
    view: ExpressionView,
}

// The native entry points lend the context and its source tree for each walk.
impl Bindings {
    fn text(&self, node: BorrowedNode<'_>) -> Name {
        unsafe { cbm_cs_node_text(self.ctx, node.as_raw()) }
    }

    fn parse(&self, node: Option<BorrowedNode<'_>>) -> Type {
        unsafe {
            node.map_or_else(
                || cbm_type_unknown(),
                |node| cbm_cs_parse_type_node(self.ctx, node.as_raw()),
            )
        }
    }

    fn eval(&self, node: BorrowedNode<'_>) -> Type {
        unsafe { cbm_cs_eval_expr_type(self.ctx, node.as_raw()) }
    }

    fn callable_name(&self, method: &CStr) -> Name {
        unsafe {
            if method.is_empty() {
                return ptr::null();
            }
            let key = method.as_ptr();
            if cbm_scope_contains(self.view.scope, key) {
                return cbm_scope_lookup_callable(self.view.scope, key);
            }
            for owner in [self.view.enclosing_class, self.view.enclosing_base] {
                let row = cbm_cs_lookup_method(self.ctx, owner, key);
                if !row.is_null() {
                    let target = cbm_cs_method_qn(row);
                    if !target.is_null() {
                        return target;
                    }
                }
            }
            let mut ambiguous = false;
            let imported =
                cbm_cs_lookup_using_static_method(self.ctx, key, &mut ambiguous);
            if ambiguous {
                return ptr::null();
            }
            if !imported.is_null() {
                return cbm_cs_method_qn(imported);
            }
            let namespace = cs_namespace_qn(self.ctx);
            if name(namespace).is_some_and(|ns| !ns.is_empty()) {
                let qualified = cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    namespace,
                    key,
                );
                let row =
                    cbm_registry_lookup_func(self.view.registry, qualified);
                if !row.is_null() {
                    let target = cbm_cs_method_qn(row);
                    if !target.is_null() {
                        return target;
                    }
                }
            }
            if self.view.registry.is_null() {
                return ptr::null();
            }
            let mut search = UniqueFunction {
                short: method,
                target: None,
                ambiguous: false,
            };
            cbm_cs_visit_free_functions(
                self.view.registry,
                visit_unique,
                (&raw mut search).cast(),
            );
            if search.ambiguous {
                ptr::null()
            } else {
                search.target.map_or(ptr::null(), CStr::as_ptr)
            }
        }
    }

    fn callable<'tree>(
        &self,
        mut node: BorrowedNode<'tree>,
    ) -> Option<(Name, BorrowedNode<'tree>)> {
        while matches!(
            node.kind().to_bytes(),
            b"argument" | b"parenthesized_expression" | b"equals_value_clause"
        ) {
            node = node
                .field(c"expression")
                .or_else(|| node.field(c"value"))
                .or_else(|| node.named_children().next())?;
        }
        unsafe {
            match node.kind().to_bytes() {
                b"identifier" | b"generic_name" => {
                    let method = name(cbm_cs_strip_generic_args(
                        self.view.arena,
                        self.text(node),
                    ))?;
                    let target = self.callable_name(method);
                    (!target.is_null()).then(|| (target, callable_leaf(node)))
                }
                b"member_access_expression" => {
                    let receiver = node
                        .field(c"expression")
                        .or_else(|| node.named_children().next())?;
                    let member = node.field(c"name").or_else(|| {
                        node.named_children()
                            .filter(|child| {
                                !child.same_as(receiver)
                                    && matches!(
                                        child.kind().to_bytes(),
                                        b"identifier" | b"generic_name"
                                    )
                            })
                            .last()
                    })?;
                    let method = cbm_cs_strip_generic_args(
                        self.view.arena,
                        self.text(member),
                    );
                    if method.is_null() {
                        return None;
                    }
                    let static_owner =
                        cbm_cs_resolve_type_name(self.ctx, self.text(receiver));
                    let row = if !cbm_registry_lookup_type(
                        self.view.registry,
                        static_owner,
                    )
                    .is_null()
                    {
                        cbm_cs_lookup_method(self.ctx, static_owner, method)
                    } else {
                        let receiver = type_name(cbm_cs_unwrap_nullable(
                            self.eval(receiver),
                        ));
                        if receiver.is_null() {
                            return None;
                        }
                        let row =
                            cbm_cs_lookup_method(self.ctx, receiver, method);
                        if row.is_null() {
                            cbm_cs_lookup_extension(self.ctx, receiver, method)
                        } else {
                            row
                        }
                    };
                    if row.is_null() {
                        return None;
                    }
                    let target = cbm_cs_method_qn(row);
                    (!target.is_null()).then(|| (target, callable_leaf(member)))
                }
                _ => None,
            }
        }
    }

    fn parameters(&self, list: BorrowedNode<'_>) {
        for parameter in list
            .named_children()
            .filter(|node| node.kind() == c"parameter")
        {
            let mut ty = parameter.field(c"type");
            let mut binding = parameter.field(c"name");
            if ty.is_none() || binding.is_none() {
                for child in parameter.named_children() {
                    if child.kind() == c"identifier" {
                        binding.get_or_insert(child);
                    } else {
                        ty.get_or_insert(child);
                    }
                }
            }
            let Some(binding) = binding else {
                continue;
            };
            let binding = self.text(binding);
            if !binding.is_null() {
                unsafe {
                    cbm_scope_bind(
                        self.view.scope.cast_mut().cast(),
                        binding,
                        self.parse(ty),
                    )
                };
            }
        }
    }

    fn local_declaration(&self, node: BorrowedNode<'_>) {
        let Some(declaration) = child_kind(node, c"variable_declaration") else {
            return;
        };
        let syntax = declaration
            .field(c"type")
            .or_else(|| declaration.named_children().next());
        let inferred = syntax.is_some_and(|node| unsafe {
            name(self.text(node)).is_some_and(|text| {
                text == c"var" || node.kind() == c"implicit_type"
            })
        });
        let declared = self.parse(syntax);
        for item in declaration
            .named_children()
            .filter(|child| child.kind() == c"variable_declarator")
        {
            let Some(binding) =
                child_kind(item, c"identifier").or_else(|| item.field(c"name"))
            else {
                continue;
            };
            let binding = self.text(binding);
            if binding.is_null() {
                continue;
            }
            let mut rhs = item.field(c"value").and_then(initializer);
            let mut ty = rhs.map_or(ptr::null(), |value| self.eval(value));
            if !known(ty) {
                let mut saw_name = false;
                for child in item.named_children() {
                    if child.kind() == c"equals_value_clause" {
                        if let Some(value) = initializer(child) {
                            rhs = Some(value);
                            let evaluated = self.eval(value);
                            if known(evaluated) {
                                ty = evaluated;
                            }
                        }
                        break;
                    }
                    if !saw_name {
                        saw_name = true;
                        continue;
                    }
                    rhs = Some(child);
                    let evaluated = self.eval(child);
                    if known(evaluated) {
                        ty = evaluated;
                        break;
                    }
                }
            }
            let binding_type = if inferred && !ty.is_null() {
                ty
            } else {
                declared
            };
            let scope = self.view.scope.cast_mut().cast();
            unsafe {
                if let Some((target, _)) =
                    rhs.and_then(|value| self.callable(value))
                {
                    cbm_scope_bind_callable(
                        scope,
                        binding,
                        binding_type,
                        target,
                    );
                } else {
                    cbm_scope_bind(scope, binding, binding_type);
                }
            }
        }
    }

    fn each(&self, node: BorrowedNode<'_>) {
        let Some(binding) = node
            .field(c"left")
            .or_else(|| child_kind(node, c"identifier"))
        else {
            return;
        };
        let binding = self.text(binding);
        if binding.is_null() {
            return;
        }
        let source = node.field(c"right").or_else(|| {
            let mut children = node
                .named_children()
                .skip_while(|child| child.kind() != c"identifier");
            children.nth(1).filter(|child| child.kind() != c"block")
        });
        unsafe {
            let mut element = source
                .and_then(|expr| view_template(self.eval(expr)))
                .and_then(|template| template.args.as_ref().copied())
                .filter(|ty| !ty.is_null())
                .unwrap_or_else(|| cbm_type_unknown());
            if let Some(syntax) = node.field(c"type") {
                let declared = self.parse(Some(syntax));
                if name(self.text(syntax)) != Some(c"var") && known(declared) {
                    element = declared;
                }
            }
            cbm_scope_bind(self.view.scope.cast_mut().cast(), binding, element);
        }
    }

    fn assignment(&self, node: BorrowedNode<'_>) {
        let (Some(left), Some(right)) =
            (node.field(c"left"), node.field(c"right"))
        else {
            return;
        };
        if left.kind() != c"identifier" {
            return;
        }
        let binding = self.text(left);
        if !binding.is_null() {
            let target = self
                .callable(right)
                .map_or(ptr::null(), |(target, _)| target);
            let _ = self.eval(right);
            unsafe {
                cbm_scope_update_callable(
                    self.view.scope.cast_mut().cast(),
                    binding,
                    target,
                )
            };
        }
    }

    fn invalidate(&self, node: BorrowedNode<'_>) {
        match node.kind().to_bytes() {
            b"method_declaration"
            | b"local_function_statement"
            | b"lambda_expression"
            | b"anonymous_method_expression"
            | b"class_declaration"
            | b"struct_declaration" => {}
            b"assignment_expression" => {
                if let Some(left) = node
                    .field(c"left")
                    .or_else(|| node.named_children().next())
                    .filter(|node| node.kind() == c"identifier")
                {
                    let binding = self.text(left);
                    if !binding.is_null() {
                        unsafe {
                            cbm_scope_update_callable(
                                self.view.scope.cast_mut().cast(),
                                binding,
                                ptr::null(),
                            )
                        };
                    }
                }
            }
            _ => {
                for child in node.named_children() {
                    self.invalidate(child);
                }
            }
        }
    }

    fn walk(&mut self, node: BorrowedNode<'_>) {
        let kind = node.kind().to_bytes();
        match kind {
            b"block" => {
                let previous = self.view.scope;
                unsafe {
                    let scope = cbm_scope_push(
                        self.view.arena,
                        previous.cast_mut().cast(),
                    )
                    .cast();
                    cbm_cs_set_scope(self.ctx, scope);
                    self.view.scope = scope;
                }
                for child in node.children() {
                    self.walk(child);
                }
                unsafe { cbm_cs_set_scope(self.ctx, previous.cast_mut()) };
                self.view.scope = previous;
                return;
            }
            b"local_declaration_statement" | b"using_statement" => {
                self.local_declaration(node)
            }
            b"for_each_statement" | b"foreach_statement" => self.each(node),
            b"assignment_expression" => self.assignment(node),
            b"invocation_expression" => unsafe {
                cbm_cs_resolve_invocation(self.ctx, node.as_raw())
            },
            b"object_creation_expression" => unsafe {
                cbm_cs_resolve_object_creation(self.ctx, node.as_raw())
            },
            _ => {}
        }
        for child in node.children() {
            if !matches!(
                child.kind().to_bytes(),
                b"class_declaration"
                    | b"struct_declaration"
                    | b"record_declaration"
                    | b"interface_declaration"
                    | b"enum_declaration"
                    | b"method_declaration"
                    | b"constructor_declaration"
                    | b"destructor_declaration"
                    | b"operator_declaration"
                    | b"conversion_operator_declaration"
                    | b"indexer_declaration"
                    | b"property_declaration"
                    | b"event_declaration"
                    | b"local_function_statement"
                    | b"namespace_declaration"
                    | b"file_scoped_namespace_declaration"
            ) {
                self.walk(child);
            }
        }
        if matches!(
            kind,
            b"if_statement"
                | b"switch_statement"
                | b"switch_expression"
                | b"for_statement"
                | b"for_each_statement"
                | b"foreach_statement"
                | b"while_statement"
                | b"do_statement"
                | b"try_statement"
        ) {
            self.invalidate(node);
        }
    }
}

fn initializer(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    if node.kind() == c"equals_value_clause" {
        node.named_children().next()
    } else {
        Some(node)
    }
}

fn known(ty: Type) -> bool {
    // SAFETY: The expression evaluator returns a live arena type or NULL.
    unsafe { ty.as_ref().is_some_and(|ty| ty.kind != 0) }
}

/// The context and node belong to the same live file.
pub(crate) unsafe fn callable_value(
    ctx: *mut CSharpContext,
    node: BorrowedNode<'_>,
) -> Option<(Name, BorrowedNode<'_>)> {
    unsafe {
        Bindings {
            ctx,
            view: cbm_cs_expression_view(ctx),
        }
        .callable(node)
    }
}

/// C lends the live file context and a node from its source tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_bind_parameters(
    ctx: *mut CSharpContext,
    node: &RawNode,
) {
    if !node.is_null() {
        unsafe {
            Bindings {
                ctx,
                view: cbm_cs_expression_view(ctx),
            }
            .parameters(BorrowedNode::from_root(node))
        };
    }
}

/// C lends the live file context and a node from its source tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_cs_walk_calls(
    ctx: *mut CSharpContext,
    node: &RawNode,
) {
    if !node.is_null() {
        unsafe {
            Bindings {
                ctx,
                view: cbm_cs_expression_view(ctx),
            }
            .walk(BorrowedNode::from_root(node))
        };
    }
}
