//! Infer Kotlin expression types and emit operator and reference occurrences.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::{Write, stderr};
use std::ptr::null;

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_bare_call::{
    cbm_kotlin_bare_signature_return, cbm_kotlin_emit_bare_call,
};
use crate::kotlin_call_dispatch::cbm_kotlin_eval_call_expression;
use crate::kotlin_declarations::name_child;
use crate::kotlin_expression_nodes::{
    cbm_kotlin_binary_operator_method,
    cbm_kotlin_callable_reference_has_ambiguous_parent,
    cbm_kotlin_eval_literal_type, cbm_kotlin_identifier_is_direct_argument,
    cbm_kotlin_index_is_write_lhs, cbm_kotlin_registered_func_qn,
    cbm_kotlin_unary_operator_method, direct_token, kotlin_lookup_method,
    kotlin_resolve_function_name, kt_materialized_constructor_qn, kt_type_qn_of,
};
use crate::kotlin_if_smart_cast::in_branches;
use crate::kotlin_member_lookup::{
    cbm_kotlin_lookup_property_type, common_parent,
};
use crate::kotlin_names::is_class;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_parse_type_node,
    cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
use crate::kotlin_type_tests::TypeTests;
use crate::kotlin_when_smart_cast::in_entries;
use crate::native_scope::{
    Scope, cbm_scope_contains, cbm_scope_lookup, cbm_scope_lookup_callable,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_sprintf};

type Name = *const c_char;

const METHOD_CONFIDENCE: f32 = 0.90;
const TOP_LEVEL_CONFIDENCE: f32 = 0.95;

#[repr(C)]
struct ExpressionContext {
    arena: *mut Arena,
    source: *const u8,
    source_len: c_int,
    registry: *const TypeRegistry,
    scope: *const Scope,
    this_type: Type,
    super_type: Type,
    it_type: Type,
    depth: *mut c_int,
    debug: bool,
    scope_slot: *mut *mut c_void,
}

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_bind(scope: *mut c_void, name: Name, ty: Type);
    fn cbm_kotlin_walk_bind_property(
        ctx: *mut KotlinContext,
        property: &RawNode,
    );
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn kotlin_lookup_property_type(
        ctx: *mut KotlinContext,
        owner: Name,
        name: Name,
    ) -> Type;
    fn cbm_kotlin_eval_navigation_call(
        ctx: *mut KotlinContext,
        site: &RawNode,
        nav: &RawNode,
    ) -> Type;
    fn cbm_kotlin_navigation_delegate(
        ctx: *mut KotlinContext,
        member: Name,
        owner: Name,
        expression: &RawNode,
        site: &RawNode,
    );
    fn cbm_kotlin_emit_expression_reference(
        ctx: *mut KotlinContext,
        target: Name,
        strategy: Name,
        reason: Name,
        confidence: f32,
        site: &RawNode,
    );
}

fn descendant<'tree>(
    node: BorrowedNode<'tree>,
    depth: u8,
) -> Option<BorrowedNode<'tree>> {
    if depth == 0 {
        return None;
    }
    if node.kind() == c"user_type" {
        return Some(node);
    }
    node.indexed_children()
        .find_map(|child| descendant(child, depth - 1))
}

fn last_child(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    node.named_children()
        .filter(|child| !child.kind().to_bytes().ends_with(b"comment"))
        .last()
}

unsafe fn type_name<'a>(ty: Type) -> Option<&'a CStr> {
    // SAFETY: The caller lends a type whose name lives in the arena.
    unsafe {
        let name = kt_type_qn_of(ty);
        (!name.is_null()).then(|| CStr::from_ptr(name))
    }
}

/// `return`, `throw` and `null` give a branch no type of its own.
unsafe fn type_is_nothing(ty: Type) -> bool {
    // SAFETY: The caller lends a type whose name lives in the arena.
    unsafe { type_name(ty) == Some(c"kotlin.Nothing") }
}

unsafe fn debug_name<'a>(name: Name) -> std::borrow::Cow<'a, str> {
    if name.is_null() {
        "?".into()
    } else {
        // SAFETY: The caller lends a NUL-terminated name through the debug print.
        unsafe { CStr::from_ptr(name) }.to_string_lossy()
    }
}

/// Whether the operator compares, which gives a `Boolean` whatever its method returns.
fn is_comparison(node: BorrowedNode<'_>, method: Name) -> bool {
    if method.is_null() {
        return direct_token(node, c"===") || direct_token(node, c"!==");
    }
    // SAFETY: The method of an operator is a static string.
    let method = unsafe { CStr::from_ptr(method) };
    method == c"equals" || method == c"compareTo"
}

/// What Kotlin gives for `+ - * / %` with these two types, if both are numbers or `Char`.
fn arithmetic(
    left: &CStr,
    right: &CStr,
    method: &CStr,
) -> Option<&'static CStr> {
    let rank = |name: &CStr| match name.to_bytes() {
        b"kotlin.Byte" | b"kotlin.Short" | b"kotlin.Int" => Some(0),
        b"kotlin.Long" => Some(1),
        b"kotlin.Float" => Some(2),
        b"kotlin.Double" => Some(3),
        _ => None,
    };
    if left == c"kotlin.Char" {
        return match (method.to_bytes(), right.to_bytes()) {
            (b"minus", b"kotlin.Char") => Some(c"kotlin.Int"),
            (b"plus" | b"minus", b"kotlin.Int") => Some(c"kotlin.Char"),
            _ => None,
        };
    }
    match rank(left)?.max(rank(right)?) {
        0 => Some(c"kotlin.Int"),
        1 => Some(c"kotlin.Long"),
        2 => Some(c"kotlin.Float"),
        _ => Some(c"kotlin.Double"),
    }
}

impl ExpressionContext {
    unsafe fn infer(
        &self,
        ctx: *mut KotlinContext,
        node: Option<BorrowedNode<'_>>,
    ) -> Type {
        // SAFETY: The depth counter remains shared with reentrant native callbacks.
        unsafe {
            let Some(node) = node else {
                return cbm_type_unknown();
            };
            if *self.depth >= 32 {
                return cbm_type_unknown();
            }
            *self.depth += 1;
            let result = self.infer_inner(ctx, node);
            *self.depth -= 1;
            if result.is_null() {
                cbm_type_unknown()
            } else {
                result
            }
        }
    }

    /// The value of an `if` or a `when` has a type when all branches have one:
    /// the same, or the nearest class or interface that all of them extend. A
    /// branch that leaves the expression with `return` or `throw` does not count.
    /// The caller infers all types first, because that also records the calls.
    unsafe fn common_type(&self, branches: &[Type]) -> Type {
        // SAFETY: The names live in the arena, and the registry is live.
        unsafe {
            let types = branches.iter().filter(|&&ty| !type_is_nothing(ty));
            let Some(&first) = types.clone().next().or(branches.first()) else {
                return cbm_type_unknown();
            };
            let names: Option<Vec<&CStr>> =
                types.map(|&ty| type_name(ty)).collect();
            let Some(names) = names else {
                return cbm_type_unknown();
            };
            if names.iter().all(|&name| name == names[0]) {
                return first;
            }
            common_parent(self.registry, &names).map_or_else(
                || cbm_type_unknown(),
                |class| cbm_type_named(self.arena.cast(), class.as_ptr()),
            )
        }
    }

    unsafe fn if_type(
        &self,
        ctx: *mut KotlinContext,
        node: BorrowedNode<'_>,
    ) -> Type {
        // SAFETY: The tree and native context stay live, and type names are
        // NUL-terminated strings in the arena.
        unsafe {
            if node.field(c"alternative").is_none() {
                return cbm_type_unknown();
            }
            let mut types = Vec::new();
            in_branches(ctx, self.arena, self.scope_slot, node, |branch| {
                types.push(self.branch_type(ctx, branch));
            });
            self.common_type(&types)
        }
    }

    /// A branch that is a block has the type of its last expression. That
    /// expression can use names from the block, and they hide the same names
    /// outside.
    unsafe fn branch_type(
        &self,
        ctx: *mut KotlinContext,
        block: BorrowedNode<'_>,
    ) -> Type {
        let is_block = |node: BorrowedNode<'_>| {
            matches!(
                node.kind().to_bytes(),
                b"block" | b"control_structure_body" | b"statements"
            )
        };
        if !is_block(block) {
            // SAFETY: The branch borrows the live context's tree. The callback reads
            // the scope of the branch, which has its casts.
            return unsafe {
                cbm_kotlin_eval_expression_type(ctx, block.as_raw())
            };
        }
        let Some(value) = last_child(block) else {
            // SAFETY: The unknown type is static.
            return unsafe { cbm_type_unknown() };
        };
        if is_block(value) {
            // SAFETY: The statements borrow the same live tree.
            return unsafe { self.branch_type(ctx, value) };
        }
        // SAFETY: The slot is the live context's current scope. It gets its
        // old value back before the borrowed tree and arena end.
        unsafe {
            let outer = *self.scope_slot;
            let scope = cbm_scope_push(self.arena, outer);
            *self.scope_slot = scope;
            let tests = TypeTests {
                ctx,
                arena: self.arena,
            };
            for statement in block.named_children() {
                match statement.kind().to_bytes() {
                    b"property_declaration" => {
                        cbm_kotlin_walk_bind_property(ctx, statement.as_raw());
                    }
                    b"function_declaration" => {
                        if let Some(name) = name_child(statement) {
                            cbm_scope_bind(
                                scope,
                                cbm_kotlin_type_node_text(ctx, name.as_raw()),
                                cbm_type_unknown(),
                            );
                        }
                    }
                    _ => {}
                }
                if !statement.same_as(value) {
                    tests.after_statement(scope, statement);
                }
            }
            let ty = cbm_kotlin_eval_expression_type(ctx, value.as_raw());
            *self.scope_slot = outer;
            ty
        }
    }

    unsafe fn infer_inner(
        &self,
        ctx: *mut KotlinContext,
        node: BorrowedNode<'_>,
    ) -> Type {
        // SAFETY: The tree, native context and arena-owned names stay live across callbacks.
        unsafe {
            let raw = node.as_raw();
            let named =
                |name: &CStr| cbm_type_named(self.arena.cast(), name.as_ptr());
            match node.kind().to_bytes() {
                b"expression"
                | b"primary_expression"
                | b"parenthesized_expression"
                | b"annotated_expression"
                | b"labeled_expression" => self.infer(ctx, node.named_child(0)),
                b"string_literal"
                | b"multiline_string_literal"
                | b"character_literal"
                | b"number_literal"
                | b"float_literal"
                | b"boolean_literal"
                | b"null_literal" => cbm_kotlin_eval_literal_type(
                    self.arena.cast(),
                    self.source,
                    self.source_len,
                    raw,
                ),
                b"identifier" | b"simple_identifier" => {
                    self.identifier(ctx, node)
                }
                b"this_expression" => self.this_type,
                b"super_expression" => self.super_type,
                b"call_expression" => cbm_kotlin_eval_call_expression(ctx, raw),
                b"navigation_expression" => {
                    cbm_kotlin_eval_navigation_call(ctx, raw, raw)
                }
                b"as_expression" => last_child(node).map_or_else(
                    || cbm_type_unknown(),
                    |ty| {
                        cbm_kotlin_parse_type_node(ctx, self.arena, ty.as_raw())
                    },
                ),
                // Like the two branches of an `if`: `a ?: return` is `a`.
                b"elvis_expression" => {
                    let sides = [node.named_child(0), last_child(node)]
                        .map(|side| self.infer(ctx, side));
                    self.common_type(&sides)
                }
                b"is_expression" => named(c"kotlin.Boolean"),
                b"binary_expression"
                | b"additive_expression"
                | b"multiplicative_expression"
                | b"comparison_expression"
                | b"equality_expression"
                | b"range_expression" => {
                    let lhs = self.infer(
                        ctx,
                        node.field(c"left").or_else(|| node.named_child(0)),
                    );
                    let method = cbm_kotlin_binary_operator_method(raw);
                    let result = if cbm_type_is_unknown(lhs) {
                        null()
                    } else {
                        operator(ctx, node, lhs, method)
                    };
                    if is_comparison(node, method) {
                        return named(c"kotlin.Boolean");
                    }
                    // The type of a call on the right would be worked out once more for
                    // each operator around it.
                    let right = last_child(node).filter(|right| {
                        let kind = right.kind().to_bytes();
                        kind.ends_with(b"_literal")
                            || kind.ends_with(b"identifier")
                    });
                    if let (false, Some(left), Some(right)) =
                        (method.is_null(), type_name(lhs), right)
                    {
                        let right = match right.kind().to_bytes() {
                            b"integer_literal" | b"hex_literal"
                            | b"bin_literal" => Some(c"kotlin.Int"),
                            b"long_literal" => Some(c"kotlin.Long"),
                            b"real_literal" => {
                                let text = cbm_kotlin_type_node_text(
                                    ctx,
                                    right.as_raw(),
                                );
                                let float = !text.is_null()
                                    && CStr::from_ptr(text)
                                        .to_bytes()
                                        .ends_with(b"f");
                                Some(if float {
                                    c"kotlin.Float"
                                } else {
                                    c"kotlin.Double"
                                })
                            }
                            b"simple_identifier" => type_name(cbm_scope_lookup(
                                self.scope,
                                cbm_kotlin_type_node_text(ctx, right.as_raw()),
                            )),
                            _ => None,
                        };
                        if let Some(number) = right.and_then(|right| {
                            arithmetic(left, right, CStr::from_ptr(method))
                        }) {
                            return named(number);
                        }
                    }
                    if result.is_null() { lhs } else { result }
                }
                b"unary_expression"
                | b"prefix_expression"
                | b"postfix_expression" => {
                    let operand = self.infer(ctx, node.named_child(0));
                    if !cbm_type_is_unknown(operand) {
                        operator(
                            ctx,
                            node,
                            operand,
                            cbm_kotlin_unary_operator_method(raw),
                        );
                    }
                    operand
                }
                b"in_expression" | b"check_expression" => {
                    if (direct_token(node, c"in") || direct_token(node, c"!in"))
                        && !direct_token(node, c"is")
                        && node.named_child_count() >= 2
                    {
                        let receiver = self.infer(ctx, last_child(node));
                        operator(ctx, node, receiver, c"contains".as_ptr());
                    }
                    named(c"kotlin.Boolean")
                }
                b"index_expression" | b"indexing_expression" => {
                    // The read operator cannot resolve writes or updates.
                    if cbm_kotlin_index_is_write_lhs(raw) {
                        return cbm_type_unknown();
                    }
                    let receiver = self.infer(ctx, node.named_child(0));
                    operator(ctx, node, receiver, c"get".as_ptr())
                }
                b"callable_reference" => self.callable_reference(ctx, node),
                b"lambda_literal"
                | b"annotated_lambda"
                | b"anonymous_function" => cbm_type_unknown(),
                b"object_literal" => {
                    let parent = node
                        .indexed_children()
                        .find(|child| child.kind() == c"delegation_specifiers")
                        .and_then(|child| descendant(child, 5));
                    parent.map_or_else(
                        || named(c"kotlin.Any"),
                        |parent| {
                            cbm_kotlin_parse_type_node(
                                ctx,
                                self.arena,
                                parent.as_raw(),
                            )
                        },
                    )
                }
                b"collection_literal" => named(c"kotlin.collections.List"),
                b"jump_expression" => {
                    // The visit records the calls in the returned value.
                    if node.named_child_count() == 1 {
                        self.infer(ctx, node.named_child(0));
                    }
                    named(c"kotlin.Nothing")
                }
                kind => {
                    if kind == b"if_expression" {
                        return self.if_type(ctx, node);
                    }
                    if kind == b"when_expression" {
                        let mut types = Vec::new();
                        in_entries(
                            ctx,
                            self.arena,
                            self.scope_slot,
                            node,
                            |branch| types.push(self.branch_type(ctx, branch)),
                        );
                        return self.common_type(&types);
                    }
                    if node.named_child_count() == 1 {
                        self.infer(ctx, node.named_child(0))
                    } else {
                        cbm_type_unknown()
                    }
                }
            }
        }
    }

    unsafe fn identifier(
        &self,
        ctx: *mut KotlinContext,
        node: BorrowedNode<'_>,
    ) -> Type {
        // SAFETY: The native strings and lexical scope belong to the live file context.
        unsafe {
            let name = cbm_kotlin_type_node_text(ctx, node.as_raw());
            if name.is_null() {
                return cbm_type_unknown();
            }
            match CStr::from_ptr(name).to_bytes() {
                b"true" | b"false" => {
                    return cbm_type_named(
                        self.arena.cast(),
                        c"kotlin.Boolean".as_ptr(),
                    );
                }
                b"null" => {
                    return cbm_type_named(
                        self.arena.cast(),
                        c"kotlin.Nothing".as_ptr(),
                    );
                }
                b"it" if !self.it_type.is_null() => {
                    // A type test can know more than the signature of the block.
                    let cast = cbm_scope_lookup(self.scope, name);
                    return if cbm_type_is_unknown(cast) {
                        self.it_type
                    } else {
                        cast
                    };
                }
                _ => {}
            }
            let ty = cbm_scope_lookup(self.scope, name);
            if cbm_scope_contains(self.scope, name) {
                let callable = cbm_scope_lookup_callable(self.scope, name);
                if !callable.is_null()
                    && cbm_kotlin_identifier_is_direct_argument(node.as_raw())
                {
                    cbm_kotlin_emit_expression_reference(
                        ctx,
                        callable,
                        c"lsp_callable_value_reference".as_ptr(),
                        name,
                        TOP_LEVEL_CONFIDENCE,
                        node.as_raw(),
                    );
                }
                cbm_kotlin_navigation_delegate(
                    ctx,
                    name,
                    null(),
                    node.as_raw(),
                    node.as_raw(),
                );
                return ty;
            }
            // A property of the object of the block, as in `app { client.get("/") }`.
            let property = cbm_kotlin_lookup_property_type(
                self.registry,
                kt_type_qn_of(self.this_type),
                name,
            );
            if !cbm_type_is_unknown(property) {
                return property;
            }
            let owner = kotlin_resolve_class_name(ctx, name);
            if !owner.is_null() && is_class(ctx, owner) {
                cbm_type_named(self.arena.cast(), owner)
            } else {
                cbm_type_unknown()
            }
        }
    }

    unsafe fn callable_reference(
        &self,
        ctx: *mut KotlinContext,
        node: BorrowedNode<'_>,
    ) -> Type {
        // SAFETY: The native names, registry and node borrow the same live file context.
        unsafe {
            if cbm_kotlin_callable_reference_has_ambiguous_parent(node.as_raw())
            {
                return cbm_type_unknown();
            }
            let count = node.named_child_count();
            if self.debug {
                let text = cbm_kotlin_type_node_text(ctx, node.as_raw());
                let _ = writeln!(
                    stderr().lock(),
                    "[kotlin_lsp] callable_ref text={} named_children={count}",
                    debug_name(text)
                );
            }
            let Some(site) = last_child(node) else {
                return cbm_type_unknown();
            };
            let member = cbm_kotlin_type_node_text(ctx, site.as_raw());
            if member.is_null() {
                return cbm_type_unknown();
            }
            if count >= 2 {
                if let Some(lhs) = node.named_child(0) {
                    return self.receiver_reference(ctx, lhs, member, site);
                }
                return cbm_type_unknown();
            }
            if cbm_scope_contains(self.scope, member) {
                let lexical = cbm_scope_lookup(self.scope, member);
                let target = cbm_scope_lookup_callable(self.scope, member);
                reference(
                    ctx,
                    target,
                    c"lsp_kt_callable_alias_ref",
                    TOP_LEVEL_CONFIDENCE,
                    site,
                );
                // A lexical binding shadows a top-level function even without a target.
                return lexical;
            }
            let class = kotlin_resolve_class_name(ctx, member);
            if !class.is_null()
                && !self.registry.is_null()
                && is_class(ctx, class)
            {
                let target = kt_materialized_constructor_qn(ctx, class);
                reference(
                    ctx,
                    target,
                    c"lsp_kt_constructor_ref",
                    TOP_LEVEL_CONFIDENCE,
                    site,
                );
                return cbm_type_unknown();
            }
            let target = kotlin_resolve_function_name(ctx, member);
            if self.debug {
                let _ = writeln!(
                    stderr().lock(),
                    "[kotlin_lsp] callable_ref member={} top_level={}",
                    debug_name(member),
                    debug_name(target)
                );
            }
            reference(
                ctx,
                target,
                c"lsp_kt_callable_ref",
                TOP_LEVEL_CONFIDENCE,
                site,
            );
            cbm_type_unknown()
        }
    }

    unsafe fn receiver_reference(
        &self,
        ctx: *mut KotlinContext,
        lhs: BorrowedNode<'_>,
        member: Name,
        site: BorrowedNode<'_>,
    ) -> Type {
        // SAFETY: Native names and type rows remain live across callbacks.
        unsafe {
            let text = cbm_kotlin_type_node_text(ctx, lhs.as_raw());
            let mut owner = null();
            if !text.is_null() {
                let class = kotlin_resolve_class_name(ctx, text);
                if !class.is_null()
                    && !self.registry.is_null()
                    && is_class(ctx, class)
                {
                    owner = class;
                }
            }
            // The grammar uses a type-shaped node for both Type::member and value::member.
            if owner.is_null() {
                let lexical = if text.is_null() {
                    null()
                } else {
                    cbm_scope_lookup(self.scope, text)
                };
                owner = kt_type_qn_of(
                    if lexical.is_null() || cbm_type_is_unknown(lexical) {
                        self.infer(ctx, Some(lhs))
                    } else {
                        lexical
                    },
                );
            }
            if self.debug {
                let _ = writeln!(
                    stderr().lock(),
                    "[kotlin_lsp] callable_ref member={} receiver={} source={}",
                    debug_name(member),
                    debug_name(owner),
                    debug_name(text)
                );
            }
            if owner.is_null() {
                return cbm_type_unknown();
            }
            if CStr::from_ptr(member) == c"class" {
                return cbm_type_named(
                    self.arena.cast(),
                    c"kotlin.reflect.KClass".as_ptr(),
                );
            }
            let method = kotlin_lookup_method(ctx, owner, member);
            let target = if method.is_null() {
                null()
            } else {
                cbm_kotlin_registered_func_qn(method)
            };
            if !target.is_null() {
                reference(
                    ctx,
                    target,
                    c"lsp_kt_callable_ref",
                    METHOD_CONFIDENCE,
                    site,
                );
            } else if !cbm_type_is_unknown(kotlin_lookup_property_type(
                ctx, owner, member,
            )) {
                // Claim the property by exact occurrence before the name-only fallback.
                let target = cbm_arena_sprintf(
                    self.arena,
                    c"%s.%s".as_ptr(),
                    owner,
                    member,
                );
                reference(
                    ctx,
                    target,
                    c"lsp_kt_property_ref",
                    METHOD_CONFIDENCE,
                    site,
                );
            }
            cbm_type_unknown()
        }
    }
}

unsafe fn operator(
    ctx: *mut KotlinContext,
    node: BorrowedNode<'_>,
    ty: Type,
    method: Name,
) -> Type {
    // SAFETY: The inputs and selected registry row stay live through row emission.
    unsafe {
        if method.is_null() {
            return null();
        }
        let owner = kt_type_qn_of(ty);
        if owner.is_null() {
            return null();
        }
        let row = kotlin_lookup_method(ctx, owner, method);
        if row.is_null() {
            return null();
        }
        let target = cbm_kotlin_registered_func_qn(row);
        if target.is_null() {
            return null();
        }
        cbm_kotlin_emit_bare_call(
            ctx,
            node.as_raw(),
            target,
            c"lsp_kt_operator".as_ptr(),
            null(),
            METHOD_CONFIDENCE,
        );
        cbm_kotlin_bare_signature_return(row)
    }
}

unsafe fn reference(
    ctx: *mut KotlinContext,
    target: Name,
    strategy: &CStr,
    confidence: f32,
    site: BorrowedNode<'_>,
) {
    if !target.is_null() {
        // SAFETY: The caller lends live context, NUL-terminated names and source node.
        unsafe {
            cbm_kotlin_emit_expression_reference(
                ctx,
                target,
                strategy.as_ptr(),
                null(),
                confidence,
                site.as_raw(),
            )
        };
    }
}

/// # Safety
/// The native adapter lends the live expression context and a non-null node from its tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_infer_expression(
    ctx: *mut KotlinContext,
    view: &ExpressionContext,
    node: &RawNode,
) -> Type {
    // SAFETY: The tree and native context stay live through callbacks.
    unsafe { view.infer(ctx, Some(BorrowedNode::from_root(node))) }
}

#[cfg(test)]
mod tests {
    use super::arithmetic;

    #[test]
    fn numbers_give_the_wider_type() {
        for (left, method, right, result) in [
            (c"Int", c"plus", c"Long", Some(c"kotlin.Long")),
            (c"Byte", c"plus", c"Short", Some(c"kotlin.Int")),
            (c"Int", c"times", c"Double", Some(c"kotlin.Double")),
            (c"Long", c"div", c"Float", Some(c"kotlin.Float")),
            (c"Char", c"minus", c"Char", Some(c"kotlin.Int")),
            (c"Char", c"plus", c"Int", Some(c"kotlin.Char")),
            (c"String", c"plus", c"Int", None),
            (c"Int", c"plus", c"Money", None),
        ] {
            let full = |name: &std::ffi::CStr| {
                let name = [b"kotlin.", name.to_bytes()].concat();
                std::ffi::CString::new(name).expect("a name without NUL")
            };
            assert_eq!(
                arithmetic(&full(left), &full(right), method),
                result,
                "{left:?} {method:?} {right:?}"
            );
        }
    }
}
