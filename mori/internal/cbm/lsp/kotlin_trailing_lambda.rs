//! Resolve Kotlin calls and select the receiver for a trailing lambda.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_call_dispatch::{
    TypedCall, cbm_kotlin_eval_call_expression, with_typed_call,
};
use crate::kotlin_constructors::cbm_kotlin_redirect_calls;
use crate::kotlin_dsl_receiver::{LAMBDA_IT, LAMBDA_RECEIVER, UNKNOWN};
use crate::kotlin_expression_nodes::{
    cbm_kotlin_registered_func_qn, kotlin_lookup_method,
    kotlin_resolve_function_name, kt_type_qn_of,
};
use crate::kotlin_lambda::cbm_kotlin_process_lambda;
use crate::kotlin_member_lookup::ancestors;
use crate::kotlin_names::{is_class, overloads, own_extension};
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_strndup,
    cbm_registry_lookup_func,
};

unsafe extern "C" {
    fn cbm_scope_push(arena: *mut Arena, parent: *mut c_void) -> *mut c_void;
    fn cbm_scope_pop(scope: *mut c_void) -> *mut c_void;
    fn cbm_scope_bind(scope: *mut c_void, name: *const c_char, ty: Type);
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_swap_in_callee(
        ctx: *mut KotlinContext,
        in_callee: bool,
    ) -> bool;
    fn cbm_kotlin_swap_known_blocks(
        ctx: *mut KotlinContext,
        blocks: *const KnownBlock,
    ) -> *const KnownBlock;
    fn cbm_kotlin_resolve_call_child(ctx: *mut KotlinContext, child: &RawNode);
    fn cbm_kotlin_enclosing_class(ctx: *const KotlinContext) -> *const c_char;
    fn cbm_kotlin_navigation_member_text(
        ctx: *mut KotlinContext,
        navigation: &RawNode,
    ) -> *mut c_char;
    fn cbm_kotlin_registered_func_decorators(
        function: *const RegisteredFunc,
    ) -> *const *const c_char;
}

/// How many arguments a call passes, a trailing lambda included.
pub(crate) fn argument_count(call: BorrowedNode<'_>) -> Option<c_int> {
    if call.kind() != c"call_expression" {
        return None;
    }
    let suffix = child_kind(call, c"call_suffix").unwrap_or(call);
    let listed = child_kind(suffix, c"value_arguments").map_or(0, |list| {
        list.named_children()
            .filter(|child| child.kind() == c"value_argument")
            .count()
    });
    let lambda = usize::from(trailing_lambda(call).is_some());
    c_int::try_from(listed + lambda).ok()
}

pub(crate) fn trailing_lambda(
    call: BorrowedNode<'_>,
) -> Option<BorrowedNode<'_>> {
    call.indexed_children().find_map(|mut node| {
        if node.kind() == c"call_suffix" {
            node = child_kind(node, c"annotated_lambda")
                .or_else(|| child_kind(node, c"lambda_literal"))?;
        }
        match node.kind().to_bytes() {
            b"annotated_lambda" => {
                Some(child_kind(node, c"lambda_literal").unwrap_or(node))
            }
            b"lambda_literal" => Some(node),
            _ => None,
        }
    })
}

/// What a call gives its lambda for `this` and `it`. Null keeps the outer one. The
/// unknown type hides it, because a wrong type is worse than none.
#[derive(Clone, Copy)]
struct LambdaTypes {
    this: Type,
    it: Type,
    /// `this` is the value before `apply`, `run` or in `with`, not that of a builder.
    scoped: bool,
    /// Whether these are the types that the function gives, also if it gives no `this`.
    known: bool,
    /// Whether the function is known to pass `it`. A named parameter needs more than the guess
    /// that an unknown function passes the object before the dot.
    passes_it: bool,
}

/// A lambda around a call, with the object around it. The chain ends at the first lambda
/// whose own object is not known.
#[repr(C)]
pub(crate) struct KnownBlock {
    outer_this: *const c_char,
    next: *const KnownBlock,
}

/// The objects around the known lambdas, the nearest first and null where there is none.
///
/// # Safety
/// The chain is null or lives on the stack of the walk that visits the call.
pub(crate) unsafe fn outer_objects(
    mut block: *const KnownBlock,
) -> Vec<*const c_char> {
    let mut objects = Vec::new();
    // SAFETY: Each block outlives the walk through its lambda.
    while let Some(known) = unsafe { block.as_ref() } {
        objects.push(known.outer_this);
        block = known.next;
    }
    objects
}

impl LambdaTypes {
    const OUTER: Self = Self {
        this: ptr::null(),
        it: ptr::null(),
        scoped: false,
        known: false,
        passes_it: false,
    };
    /// For a function that gives its lambda no receiver.
    const NO_RECEIVER: Self = Self {
        known: true,
        ..Self::OUTER
    };

    fn unknown() -> Self {
        // SAFETY: The unknown type is a static value.
        unsafe {
            Self {
                this: cbm_type_unknown(),
                it: cbm_type_unknown(),
                ..Self::OUTER
            }
        }
    }

    /// The types for the block of a function that Mori does not know. It can have a
    /// receiver, so one that a builder gave is hidden. That of the function around the
    /// call, bound as `this` in the scope, stays: it is right for most of such blocks.
    unsafe fn unknown_block(scope: *mut c_void, this: Type) -> Self {
        // SAFETY: The scope and both types are live.
        unsafe {
            let own = kt_type_qn_of(cbm_scope_lookup(
                scope.cast(),
                ffi_output::c_str(c"this"),
            ));
            let current = without_library_builders(kt_type_qn_of(this));
            let from_builder = !this.is_null()
                && (own.is_null()
                    || current.is_null()
                    || CStr::from_ptr(own) != CStr::from_ptr(current));
            Self {
                this: if from_builder {
                    cbm_type_unknown()
                } else {
                    ptr::null()
                },
                ..Self::OUTER
            }
        }
    }

    /// The types for a function that no file of the project shows. Only library
    /// functions whose lambda has no receiver keep the outer one.
    fn library(name: &CStr, unknown_block: Self) -> Self {
        match name.to_bytes() {
            b"run" | b"runCatching" | b"apply" | b"synchronized" | b"lazy"
            | b"require" | b"check" | b"assert" | b"measureTime"
            | b"measureTimeMillis" | b"measureNanoTime" => Self::NO_RECEIVER,
            b"let" | b"also" | b"repeat" | b"requireNotNull"
            | b"checkNotNull" => Self {
                it: Self::unknown().it,
                ..Self::NO_RECEIVER
            },
            _ => unknown_block,
        }
    }
}

/// The library type that `buildList { }` and the like give their block, as one letter.
fn library_builder(function: &CStr) -> Option<u8> {
    match function.to_bytes() {
        b"buildList" | b"buildSet" => Some(b'L'),
        b"buildMap" => Some(b'M'),
        b"buildString" => Some(b'S'),
        _ => None,
    }
}

/// Whether the library type of a builder has a function of this name.
fn builder_has(builder: u8, name: &[u8]) -> bool {
    match name {
        b"clear" | b"contains" | b"equals" | b"filter" | b"first"
        | b"forEach" | b"get" | b"hashCode" | b"isEmpty" | b"isNotEmpty"
        | b"last" | b"map" | b"remove" | b"set" | b"toString" => true,
        b"add" | b"addAll" | b"addFirst" | b"addLast" | b"containsAll"
        | b"indexOf" | b"iterator" | b"lastIndexOf" | b"listIterator"
        | b"removeAll" | b"removeAt" | b"removeFirst" | b"removeIf"
        | b"removeLast" | b"replaceAll" | b"retainAll" | b"reverse"
        | b"shuffle" | b"sort" | b"sortBy" | b"sortWith" | b"subList" => {
            builder == b'L'
        }
        b"compute" | b"computeIfAbsent" | b"computeIfPresent"
        | b"containsKey" | b"containsValue" | b"getOrDefault" | b"getOrElse"
        | b"getOrPut" | b"getValue" | b"merge" | b"put" | b"putAll"
        | b"putIfAbsent" | b"replace" => builder == b'M',
        b"append" | b"appendCodePoint" | b"appendLine" | b"appendRange"
        | b"capacity" | b"delete" | b"deleteAt" | b"deleteCharAt"
        | b"deleteRange" | b"insert" | b"insertRange" | b"setCharAt"
        | b"setLength" | b"setRange" | b"subSequence" | b"substring"
        | b"trim" | b"trimToSize" => builder == b'S',
        _ => false,
    }
}

/// The receiver inside a library builder: `?L|app.Row` is a list, then `app.Row`.
unsafe fn library_receiver(
    arena: *mut Arena,
    builder: u8,
    outer: *const c_char,
) -> Type {
    let mut name = vec![UNDECIDED, builder, b'|'];
    if !outer.is_null() {
        // SAFETY: The outer class name is live.
        name.extend_from_slice(unsafe { CStr::from_ptr(outer) }.to_bytes());
    }
    // SAFETY: The arena copies the name.
    unsafe { named_receiver(arena, &name) }
}

/// The receiver around the library builders in `receiver`, null when there is none.
/// `None` when the type of such a builder has a function `name` itself.
///
/// # Safety
/// `receiver` is null or a live string.
pub(crate) unsafe fn around_library_builders(
    mut receiver: *const c_char,
    name: &CStr,
) -> Option<*const c_char> {
    if receiver.is_null() {
        return Some(receiver);
    }
    // SAFETY: Each step stays inside the string: it has the three bytes it skips.
    unsafe {
        while let [UNDECIDED, builder, b'|', ..] =
            CStr::from_ptr(receiver).to_bytes()
        {
            if builder_has(*builder, name.to_bytes()) {
                return None;
            }
            receiver = receiver.add(3);
        }
        Some(if *receiver == 0 {
            ptr::null()
        } else {
            receiver
        })
    }
}

/// The receiver around all library builders in `receiver`.
unsafe fn without_library_builders(
    mut receiver: *const c_char,
) -> *const c_char {
    // SAFETY: Each step stays inside the live string.
    unsafe {
        while !receiver.is_null()
            && let [UNDECIDED, _, b'|', ..] = CStr::from_ptr(receiver).to_bytes()
        {
            receiver = receiver.add(3);
        }
    }
    receiver
}

unsafe fn named_receiver(arena: *mut Arena, name: &[u8]) -> Type {
    // SAFETY: The arena copies the name and keeps it for the type.
    unsafe {
        let name = cbm_arena_strndup(arena, name.as_ptr().cast(), name.len());
        if name.is_null() {
            cbm_type_unknown()
        } else {
            cbm_type_named(arena.cast(), name)
        }
    }
}

/// Starts the name of the receiver when a builder of the class after it does not show
/// the receiver of its lambda. No class has such a name.
pub(crate) const UNDECIDED: u8 = b'?';

/// The receiver for the lambda of a builder in `class` that does not show it.
unsafe fn undecided_type(arena: *mut Arena, class: *const c_char) -> Type {
    // SAFETY: The class name is live, and the arena copies the new one.
    unsafe {
        let mut name = vec![UNDECIDED];
        name.extend_from_slice(CStr::from_ptr(class).to_bytes());
        named_receiver(arena, &name)
    }
}

// The types that the declaration gives its lambda, `None` when it says nothing.
// The function and the null-terminated decorator list belong to the live registry.
unsafe fn declared_types(
    arena: *mut Arena,
    function: *const RegisteredFunc,
) -> Option<LambdaTypes> {
    if function.is_null() {
        return None;
    }
    // SAFETY: Decorators and strings are registry-owned; the result uses the live arena.
    unsafe {
        let mut decorators = cbm_kotlin_registered_func_decorators(function);
        if decorators.is_null() {
            return None;
        }
        let (mut this, mut it) = (None, None);
        while !(*decorators).is_null() {
            let value = *decorators;
            let ty = |prefix: &[u8]| {
                let name =
                    CStr::from_ptr(value).to_bytes().strip_prefix(prefix)?;
                Some(if name.is_empty() {
                    ptr::null()
                } else if name == UNKNOWN.to_bytes() {
                    cbm_type_unknown()
                } else {
                    cbm_type_named(arena.cast(), value.add(prefix.len()))
                })
            };
            this = this.or_else(|| ty(LAMBDA_RECEIVER));
            it = it.or_else(|| ty(LAMBDA_IT));
            decorators = decorators.add(1);
        }
        this.map(|this| LambdaTypes {
            this,
            it: it.unwrap_or(ptr::null()),
            scoped: false,
            known: this.is_null() || !cbm_type_is_unknown(this),
            passes_it: true,
        })
    }
}

/// The decorators of a function, which say what its lambda gets.
unsafe fn record<'a>(function: *const RegisteredFunc) -> Vec<&'a CStr> {
    // SAFETY: The registry owns the list, which ends with null, and its strings.
    unsafe {
        let list = cbm_kotlin_registered_func_decorators(function);
        (0..)
            .map_while(|index| {
                (!list.is_null() && !(*list.add(index)).is_null())
                    .then(|| CStr::from_ptr(*list.add(index)))
            })
            .collect()
    }
}

/// The types for a call that names `found`. If other functions of that name fit the call
/// too and their lambdas get something else, nothing is known.
unsafe fn called_types(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    found: *const RegisteredFunc,
    call: BorrowedNode<'_>,
    missing: LambdaTypes,
) -> Option<LambdaTypes> {
    // SAFETY: The registry of the context owns the functions.
    unsafe {
        let types = declared_types(arena, found)?;
        if is_library(cbm_kotlin_registered_func_qn(found)) {
            return Some(types);
        }
        let rows = overloads(ctx, found, argument_count(call));
        let Some((&first, others)) = rows.split_first() else {
            return Some(types);
        };
        let wanted = record(first);
        if others.iter().all(|&row| record(row) == wanted) {
            declared_types(arena, first)
        } else {
            Some(LambdaTypes {
                it: cbm_type_unknown(),
                ..missing
            })
        }
    }
}

unsafe fn is_library(qn: *const c_char) -> bool {
    // SAFETY: A name that is not null is a live C string.
    !qn.is_null()
        && unsafe { CStr::from_ptr(qn) }
            .to_bytes()
            .starts_with(b"kotlin.")
}

/// The types that a method of the project gives its lambda. Without a record of its
/// lambda it gives `missing`. `None`
/// for a method that is not found and for one of the library.
unsafe fn method_types(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    class: *const c_char,
    name: *const c_char,
    call: BorrowedNode<'_>,
    missing: LambdaTypes,
) -> Option<LambdaTypes> {
    // SAFETY: The names and the registry of the context are live.
    unsafe {
        if class.is_null() {
            return None;
        }
        let method = kotlin_lookup_method(ctx, class, name);
        if method.is_null() {
            return None;
        }
        called_types(ctx, arena, method, call, missing).or_else(|| {
            let scope_function = matches!(
                CStr::from_ptr(name).to_bytes(),
                b"let" | b"also" | b"apply" | b"run" | b"with"
            );
            let library = is_library(cbm_kotlin_registered_func_qn(method));
            (!scope_function && !library).then_some(missing)
        })
    }
}

/// The types for an extension of the project that has the name of a library function, such as
/// `fun Cat.run(b: (Car) -> Int)`. Kotlin takes it before the one of the library.
unsafe fn own_scope_function(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    class: *const c_char,
    name: *const c_char,
    call: BorrowedNode<'_>,
) -> Option<LambdaTypes> {
    if class.is_null() {
        return None;
    }
    // SAFETY: The names and the registry of the context are live.
    unsafe {
        let name = CStr::from_ptr(name);
        if !matches!(
            name.to_bytes(),
            b"let"
                | b"also"
                | b"apply"
                | b"run"
                | b"takeIf"
                | b"takeUnless"
                | b"use"
        ) {
            return None;
        }
        let class = CStr::from_ptr(class);
        let own = own_extension(ctx, class, name, argument_count(call)?);
        called_types(ctx, arena, own, call, LambdaTypes::unknown())
    }
}

/// The value of the first argument of a call.
fn first_argument(call: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    let suffix = child_kind(call, c"call_suffix").unwrap_or(call);
    child_kind(child_kind(suffix, c"value_arguments")?, c"value_argument")?
        .named_children()
        .last()
}

/// Whether the walk is in a call that another call follows, or in the lambda of one.
///
/// # Safety
/// The caller lends a live context.
unsafe fn in_callee(ctx: *mut KotlinContext) -> bool {
    // SAFETY: The caller lends the context, and the flag is put back at once.
    unsafe {
        let in_callee = cbm_kotlin_swap_in_callee(ctx, true);
        cbm_kotlin_swap_in_callee(ctx, in_callee);
        in_callee
    }
}

// The call borrows the context's tree. The registry and arena stay live.
unsafe fn lambda_types(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut c_void,
    this: Type,
    call: BorrowedNode<'_>,
    callee: BorrowedNode<'_>,
) -> LambdaTypes {
    // SAFETY: All nodes, names, and types borrow the live context or the registry.
    unsafe {
        let known = |ty: Type| {
            if ty.is_null() { cbm_type_unknown() } else { ty }
        };
        let in_callee = in_callee(ctx);
        // What an unknown function passes is not the `it` around it.
        let unknown_it = if in_callee {
            cbm_type_unknown()
        } else {
            ptr::null()
        };
        let unknown_block = LambdaTypes {
            it: unknown_it,
            ..LambdaTypes::unknown_block(scope, this)
        };
        // `run`, `apply` and `with` pass no `it`, so it stays the one around the call.
        let value = |ty: Type| {
            if ty.is_null() || cbm_type_is_unknown(ty) {
                LambdaTypes {
                    it: ptr::null(),
                    ..unknown_block
                }
            } else {
                LambdaTypes {
                    this: ty,
                    scoped: true,
                    known: true,
                    ..LambdaTypes::OUTER
                }
            }
        };
        match callee.kind().to_bytes() {
            b"navigation_expression" => {
                let Some(receiver) = callee.named_children().next() else {
                    return LambdaTypes::OUTER;
                };
                let outer =
                    cbm_kotlin_eval_expression_type(ctx, receiver.as_raw());
                let member =
                    cbm_kotlin_navigation_member_text(ctx, callee.as_raw());
                if member.is_null() {
                    return LambdaTypes::OUTER;
                }
                let class = kt_type_qn_of(outer);
                if let Some(mut types) = method_types(
                    ctx,
                    arena,
                    class,
                    member,
                    call,
                    LambdaTypes::unknown(),
                )
                .or_else(|| own_scope_function(ctx, arena, class, member, call))
                {
                    if !types.this.is_null() && cbm_type_is_unknown(types.this) {
                        types.this = undecided_type(arena, class);
                    }
                    return types;
                }
                match CStr::from_ptr(member).to_bytes() {
                    b"let" | b"also" | b"takeIf" | b"takeUnless" | b"use" => {
                        LambdaTypes {
                            it: known(outer),
                            passes_it: true,
                            ..LambdaTypes::NO_RECEIVER
                        }
                    }
                    b"apply" | b"run" => LambdaTypes {
                        it: if in_callee {
                            ptr::null()
                        } else {
                            known_or_outer(outer)
                        },
                        ..value(outer)
                    },
                    _ => LambdaTypes {
                        // The lambda of `forEach`, `map` and the like has no receiver,
                        // so `this` stays the one around the call.
                        this: if is_library_type(class) {
                            ptr::null()
                        } else {
                            known_or_outer(outer)
                        },
                        // The object before the dot is only a guess for `it`.
                        it: if in_callee {
                            unknown_it
                        } else {
                            known_or_outer(outer)
                        },
                        known: is_library_type(class),
                        ..LambdaTypes::OUTER
                    },
                }
            }
            b"identifier" | b"simple_identifier" => {
                let name = cbm_kotlin_type_node_text(ctx, callee.as_raw());
                if name.is_null() {
                    return LambdaTypes::OUTER;
                }
                // A method of the current receiver goes first, then one of the class
                // around the call, then other functions.
                let receiver = around_library_builders(
                    kt_type_qn_of(this),
                    CStr::from_ptr(name),
                )
                .unwrap_or(ptr::null());
                for class in [receiver, cbm_kotlin_enclosing_class(ctx)] {
                    if let Some(types) = method_types(
                        ctx,
                        arena,
                        class,
                        name,
                        call,
                        unknown_block,
                    ) {
                        return types;
                    }
                }
                let qn = kotlin_resolve_function_name(ctx, name);
                if !qn.is_null() && !registry.is_null() {
                    let function = cbm_registry_lookup_func(registry, qn);
                    if let Some(types) =
                        called_types(ctx, arena, function, call, unknown_block)
                    {
                        return types;
                    }
                }
                let library = qn.is_null()
                    || CStr::from_ptr(qn).to_bytes().starts_with(b"kotlin.");
                if library && CStr::from_ptr(name) == c"with" {
                    return value(first_argument(call).map_or(
                        ptr::null(),
                        |argument| {
                            cbm_kotlin_eval_expression_type(
                                ctx,
                                argument.as_raw(),
                            )
                        },
                    ));
                }
                if library
                    && let Some(builder) = library_builder(CStr::from_ptr(name))
                {
                    return LambdaTypes {
                        this: library_receiver(
                            arena,
                            builder,
                            kt_type_qn_of(this),
                        ),
                        ..LambdaTypes::OUTER
                    };
                }
                if library {
                    LambdaTypes::library(CStr::from_ptr(name), unknown_block)
                } else {
                    unknown_block
                }
            }
            _ => LambdaTypes {
                it: unknown_it,
                ..LambdaTypes::OUTER
            },
        }
    }
}

/// Whether the project declares the class and all its parents, so that every method of it is
/// known.
unsafe fn is_whole_class(
    ctx: *mut KotlinContext,
    registry: *const TypeRegistry,
    class: *const c_char,
) -> bool {
    // SAFETY: The context, its registry and the class name are live.
    unsafe {
        !class.is_null()
            && !registry.is_null()
            && ancestors(registry, CStr::from_ptr(class))
                .iter()
                .all(|name| is_class(ctx, name.as_ptr()))
    }
}

/// Whether the class is one of the Kotlin library, such as `kotlin.collections.Set`.
unsafe fn is_library_type(class: *const c_char) -> bool {
    // SAFETY: The class name is null or a live string.
    !class.is_null()
        && unsafe { CStr::from_ptr(class) }
            .to_bytes()
            .starts_with(b"kotlin.")
}

/// Null for the unknown type.
unsafe fn known_or_outer(ty: Type) -> Type {
    // SAFETY: The type is null or lives in the resolver arena.
    if unsafe { cbm_type_is_unknown(ty) } {
        ptr::null()
    } else {
        ty
    }
}

/// # Safety
/// The caller lends a node from its live tree and the context, arena,
/// registry, and scope and receiver slots used by resolver callbacks.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_process_call_with_lambda(
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    it_type: *mut Type,
    this_type: *mut Type,
    call: &RawNode,
) {
    // SAFETY: The call and its descendants borrow the caller's live tree.
    let call = unsafe { BorrowedNode::from_root(call) };
    // SAFETY: The callbacks borrow the live tree and context.
    unsafe {
        // In `a.let { .. }.b()` the callee of the last call holds the one before. Each call
        // is typed once, from the one before it, and only then its arguments are read.
        let chain: Vec<_> =
            std::iter::successors(Some(call), |call| call_before(*call))
                .collect();
        let walk = ChainWalk {
            ctx,
            arena,
            registry,
            scope,
            it_type,
            this_type,
        };
        let mut before = None;
        let outer = call;
        for call in chain.into_iter().rev() {
            let ty = with_typed_call(ctx, before.as_ref(), || {
                cbm_kotlin_eval_call_expression(ctx, call.as_raw())
            });
            if call.same_as(outer) {
                walk.arguments(before.as_ref(), call);
            } else {
                let around = cbm_kotlin_swap_in_callee(ctx, true);
                walk.arguments(before.as_ref(), call);
                cbm_kotlin_swap_in_callee(ctx, around);
            }
            before = Some(TypedCall { call, ty });
        }
    }
}

/// The call that the callee of this one starts with, as `a.b()` in `a.b().c.d()`.
fn call_before(call: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    let mut node = call.named_children().next()?;
    loop {
        node = match node.kind().to_bytes() {
            b"call_expression" => return Some(node),
            b"navigation_expression"
            | b"parenthesized_expression"
            | b"postfix_expression"
            | b"indexing_expression" => node.named_children().next()?,
            _ => return None,
        };
    }
}

/// The resolver state for the calls of one chain.
struct ChainWalk {
    ctx: *mut KotlinContext,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *mut *mut c_void,
    it_type: *mut Type,
    this_type: *mut Type,
}

impl ChainWalk {
    /// Walks the arguments of one call and its lambda. `before` is the call before it.
    unsafe fn arguments(
        &self,
        before: Option<&TypedCall<'_>>,
        call: BorrowedNode<'_>,
    ) {
        let Self {
            ctx,
            arena,
            registry,
            scope,
            it_type,
            this_type,
        } = *self;
        // SAFETY: The callbacks borrow the live tree and context.
        unsafe {
            for child in call
                .indexed_children()
                .filter(|child| child.is_named())
                .skip(1)
            {
                cbm_kotlin_resolve_call_child(ctx, child.as_raw());
            }
            if let Some(lambda) = trailing_lambda(call)
                && let Some(callee) =
                    call.indexed_children().find(|child| child.is_named())
            {
                // What is before this lambda is already reported.
                let calls = cbm_kotlin_redirect_calls(ctx, ptr::null_mut());
                let types = with_typed_call(ctx, before, || {
                    lambda_types(
                        ctx, arena, registry, *scope, *this_type, call, callee,
                    )
                });
                cbm_kotlin_redirect_calls(ctx, calls);
                let outer = *this_type;
                let block = KnownBlock {
                    outer_this: if cbm_type_is_unknown(outer) {
                        ptr::null()
                    } else {
                        kt_type_qn_of(outer)
                    },
                    next: cbm_kotlin_swap_known_blocks(ctx, ptr::null()),
                };
                let known = types.known
                    && (types.this.is_null()
                        || is_whole_class(
                            ctx,
                            registry,
                            kt_type_qn_of(types.this),
                        ));
                cbm_kotlin_swap_known_blocks(
                    ctx,
                    if known { &raw const block } else { ptr::null() },
                );
                if types.scoped {
                    *scope = cbm_scope_push(arena, *scope);
                    cbm_scope_bind(
                        *scope,
                        ffi_output::c_str(c"this"),
                        types.this,
                    );
                }
                cbm_kotlin_process_lambda(
                    ctx,
                    arena,
                    scope,
                    it_type,
                    this_type,
                    types.this,
                    types.it,
                    types.passes_it,
                    lambda.as_raw(),
                );
                cbm_kotlin_swap_known_blocks(ctx, block.next);
                if types.scoped {
                    *scope = cbm_scope_pop(*scope);
                }
            }
        }
    }
}
