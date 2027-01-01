//! Resolve bare Kotlin calls in lexical and receiver order.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_ast_signature::is_extension;
use crate::kotlin_companion::visible_companions;
use crate::kotlin_constructors::{
    KnownArguments, constructor_target, has_constructor,
};
use crate::kotlin_expression_nodes::{
    cbm_kotlin_registered_func_qn, kotlin_lookup_method, kt_type_qn_of,
};
use crate::kotlin_member_lookup::{
    function_parameters_of, kt_join_dot, property_type,
};
use crate::kotlin_names::{
    Around, call_return, called_function, callee, cannot_take,
    function_confidence, imports_other, is_class, is_extension_of,
    is_function_like_class, is_plain_function_as_likely,
    needs_no_other_receiver, reject, reject_methods, surely_takes,
};
use crate::kotlin_trailing_lambda::{
    KnownBlock, UNDECIDED, argument_count, around_library_builders,
    outer_objects,
};
use crate::kotlin_type_node::{KotlinContext, kotlin_resolve_class_name};
use crate::native_scope::{
    cbm_scope_contains, cbm_scope_lookup, cbm_scope_lookup_callable,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_registry_lookup_func,
};

type Name = *const c_char;

/// Whether the class is one of the libraries that every file sees, such as `kotlin.String`.
/// Mori does not know the constructors of these.
fn is_built_in(class: &CStr) -> bool {
    let class = class.to_bytes();
    class.starts_with(b"kotlin.") || class.starts_with(b"java.")
}

/// The confidence in a function with the name of a class. It is above that of the pass over one
/// file, which may see only the class.
const FUNCTION_LIKE_CLASS: f32 = 0.96;

#[repr(C)]
struct CallView {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *const c_void,
    this_type: Type,
    enclosing_class: Name,
    known_blocks: *const KnownBlock,
}

#[repr(C)]
struct BoundCall {
    returns: Type,
    callable: bool,
    function: bool,
}

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    pub(crate) fn cbm_kotlin_bare_signature_return(
        function: *const RegisteredFunc,
    ) -> Type;
    fn cbm_kotlin_bare_bound_call(ty: Type) -> BoundCall;
    fn cbm_kotlin_is_private(row: *const RegisteredFunc) -> bool;
    fn cbm_kotlin_navigation_is_object(
        registry: *const TypeRegistry,
        owner: Name,
    ) -> bool;
    fn cbm_kotlin_type_is_alias(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> bool;
    pub(crate) fn cbm_kotlin_emit_bare_call(
        ctx: *mut KotlinContext,
        call: &RawNode,
        target: Name,
        strategy: Name,
        alias: Name,
        confidence: f32,
    );
}

unsafe fn known_qn(ty: Type) -> Name {
    // SAFETY: Non-null types belong to the resolver arena.
    unsafe {
        if ty.is_null() || cbm_type_is_unknown(ty) {
            ptr::null()
        } else {
            kt_type_qn_of(ty)
        }
    }
}

unsafe fn method(
    ctx: *mut KotlinContext,
    owner: Name,
    name: Name,
) -> (*const RegisteredFunc, Name) {
    // SAFETY: The context and non-null names are live.
    unsafe {
        let row = kotlin_lookup_method(ctx, owner, name);
        let qn = if row.is_null() {
            ptr::null()
        } else {
            cbm_kotlin_registered_func_qn(row)
        };
        (row, qn)
    }
}

unsafe fn yields_to_member(
    ctx: *mut KotlinContext,
    this_qn: Name,
    name: Name,
    bound: Type,
) -> bool {
    if bound.is_null() || this_qn.is_null() {
        return false;
    }
    // SAFETY: The context, type and non-null names remain live.
    unsafe {
        if cbm_type_is_unknown(bound) {
            return false;
        }
        let value_qn = kt_type_qn_of(bound);
        if !value_qn.is_null()
            && !kotlin_lookup_method(ctx, value_qn, ffi_output::c_str(c"invoke"))
                .is_null()
        {
            return false;
        }
        let (_, qn) = method(ctx, this_qn, name);
        !qn.is_null()
            && CStr::from_ptr(qn)
                .to_bytes()
                .strip_prefix(CStr::from_ptr(this_qn).to_bytes())
                .is_some_and(|suffix| suffix.starts_with(b"."))
    }
}

/// What a call of its name does to a property of an object.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PropertyCall {
    /// There is no such property, or it cannot take the call. Kotlin looks further.
    No,
    /// The property may take it, but its type is not known.
    Open,
    Yes,
}

/// Whether the call at `site` runs the function in a property of the object, so that Kotlin
/// looks no further. A value of a known type without `invoke` cannot be called.
pub(crate) unsafe fn property_call(
    ctx: *mut KotlinContext,
    registry: *const TypeRegistry,
    object: Name,
    name: Name,
    site: &RawNode,
) -> PropertyCall {
    if registry.is_null() || object.is_null() {
        return PropertyCall::No;
    }
    // SAFETY: The registry owns its rows, and the names are live.
    unsafe {
        let (class, property) = (CStr::from_ptr(object), CStr::from_ptr(name));
        let Some(ty) = property_type(registry, class, property) else {
            return PropertyCall::No;
        };
        let value = known_qn(ty);
        let takes = if let Some(parameters) =
            function_parameters_of(registry, class, property)
        {
            KnownArguments::new(ctx, BorrowedNode::from_root(site))
                .fit_property(parameters)
        } else if value.is_null() || CStr::from_ptr(value) == c"kotlin.Any" {
            // From another file, a property without a written type comes as `Any`.
            return PropertyCall::Open;
        } else {
            let invoke = ffi_output::c_str(c"invoke");
            cbm_kotlin_type_is_alias(registry, value)
                || !kotlin_lookup_method(ctx, value, invoke).is_null()
                    && !KnownArguments::new(ctx, BorrowedNode::from_root(site))
                        .rule_out(value, invoke)
        };
        if takes {
            PropertyCall::Yes
        } else {
            PropertyCall::No
        }
    }
}

/// The method that a call without a receiver means on this object, or null.
unsafe fn method_on(
    ctx: *mut KotlinContext,
    site: &RawNode,
    owner: Name,
    name: Name,
) -> *const RegisteredFunc {
    if owner.is_null() {
        return ptr::null();
    }
    // SAFETY: The assigned receiver, call site and context are live.
    unsafe {
        let arguments = argument_count(BorrowedNode::from_root(site));
        let row = callee(ctx, owner, name, arguments, site);
        if row.is_null() || is_plain_function_as_likely(ctx, row, site) {
            return ptr::null();
        }
        row
    }
}

/// Whether the method is private to a class that the call is not in.
unsafe fn is_hidden(row: *const RegisteredFunc, enclosing_class: Name) -> bool {
    // SAFETY: A non-null row and its name belong to the live registry.
    unsafe {
        if row.is_null() || !cbm_kotlin_is_private(row) {
            return false;
        }
        let qn = cbm_kotlin_registered_func_qn(row);
        if qn.is_null() || enclosing_class.is_null() {
            return true;
        }
        let qn = CStr::from_ptr(qn).to_bytes();
        let Some(dot) = qn.iter().rposition(|&byte| byte == b'.') else {
            return true;
        };
        // A class nested in the owner sees the method too.
        !CStr::from_ptr(enclosing_class)
            .to_bytes()
            .strip_prefix(&qn[..dot])
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"."))
    }
}

unsafe fn dispatch_receiver(
    ctx: *mut KotlinContext,
    site: &RawNode,
    owner: Name,
    name: Name,
) -> Option<Type> {
    // SAFETY: The caller lends the receiver, the call site and the context.
    unsafe { call_method(ctx, site, method_on(ctx, site, owner, name)) }
}

unsafe fn call_method(
    ctx: *mut KotlinContext,
    site: &RawNode,
    row: *const RegisteredFunc,
) -> Option<Type> {
    if row.is_null() {
        return None;
    }
    // SAFETY: The registry of the live context owns the row.
    unsafe {
        let qn = cbm_kotlin_registered_func_qn(row);
        if qn.is_null() {
            return None;
        }
        cbm_kotlin_emit_bare_call(
            ctx,
            site,
            qn,
            ffi_output::c_str(c"lsp_kt_this"),
            ptr::null(),
            0.70,
        );
        let result = call_return(ctx, row, site);
        Some(if result.is_null() {
            cbm_type_unknown()
        } else {
            result
        })
    }
}

fn stdlib_return(qn: &CStr) -> Option<&'static CStr> {
    Some(match qn.to_bytes() {
        b"kotlin.collections.listOf" => c"kotlin.collections.List",
        b"kotlin.collections.listOfNotNull" => c"kotlin.collections.List",
        b"kotlin.collections.mutableListOf" => c"kotlin.collections.MutableList",
        b"kotlin.collections.arrayListOf" => c"kotlin.collections.ArrayList",
        b"kotlin.collections.emptyList" => c"kotlin.collections.List",
        b"kotlin.collections.setOf" => c"kotlin.collections.Set",
        b"kotlin.collections.mutableSetOf" => c"kotlin.collections.MutableSet",
        b"kotlin.collections.hashSetOf" => c"kotlin.collections.HashSet",
        b"kotlin.collections.linkedSetOf" => c"kotlin.collections.LinkedHashSet",
        b"kotlin.collections.emptySet" => c"kotlin.collections.Set",
        b"kotlin.collections.mapOf" => c"kotlin.collections.Map",
        b"kotlin.collections.mutableMapOf" => c"kotlin.collections.MutableMap",
        b"kotlin.collections.hashMapOf" => c"kotlin.collections.HashMap",
        b"kotlin.collections.linkedMapOf" => c"kotlin.collections.LinkedHashMap",
        b"kotlin.collections.emptyMap" => c"kotlin.collections.Map",
        b"kotlin.arrayOf" => c"kotlin.Array",
        b"kotlin.arrayOfNulls" => c"kotlin.Array",
        b"kotlin.emptyArray" => c"kotlin.Array",
        b"kotlin.intArrayOf" => c"kotlin.IntArray",
        b"kotlin.longArrayOf" => c"kotlin.LongArray",
        b"kotlin.floatArrayOf" => c"kotlin.FloatArray",
        b"kotlin.doubleArrayOf" => c"kotlin.DoubleArray",
        b"kotlin.byteArrayOf" => c"kotlin.ByteArray",
        b"kotlin.booleanArrayOf" => c"kotlin.BooleanArray",
        b"kotlin.charArrayOf" => c"kotlin.CharArray",
        b"kotlin.sequences.sequenceOf" => c"kotlin.sequences.Sequence",
        b"kotlin.sequences.emptySequence" => c"kotlin.sequences.Sequence",
        b"kotlin.sequences.generateSequence" => c"kotlin.sequences.Sequence",
        b"kotlin.sequences.sequence" => c"kotlin.sequences.Sequence",
        b"kotlin.io.readLine" => c"kotlin.String",
        b"kotlin.io.readln" => c"kotlin.String",
        b"kotlin.text.buildString" => c"kotlin.String",
        b"kotlin.lazy" => c"kotlin.Lazy",
        b"kotlin.lazyOf" => c"kotlin.Lazy",
        b"kotlin.runCatching" => c"kotlin.Result",
        b"kotlin.to" => c"kotlin.Pair",
        b"kotlin.error" | b"kotlin.TODO" => c"kotlin.Nothing",
        _ => return None,
    })
}

/// Whether an object can be the receiver of this call that the resolver does not know:
/// in a lambda, in an object expression, in a nested class, in a local extension function,
/// or in a local function of an extension. The object is known in the `known` lambdas
/// nearest to the call.
fn has_other_receiver(call: BorrowedNode<'_>, mut known: usize) -> bool {
    let (mut classes, mut functions) = (0, 0);
    let mut in_extension = false;
    let mut node = call;
    while let Some(parent) = node.parent() {
        match parent.kind().to_bytes() {
            // The extension around the call is a local one.
            b"lambda_literal" | b"function_declaration" if in_extension => {
                return true;
            }
            b"lambda_literal" if known > 0 => known -= 1,
            b"lambda_literal" | b"object_literal" | b"anonymous_function" => {
                return true;
            }
            b"class_body" | b"enum_class_body" => classes += 1,
            b"function_declaration" => {
                functions += 1;
                in_extension = is_extension(parent);
                if functions > 1 && in_extension {
                    return true;
                }
            }
            _ => {}
        }
        node = parent;
    }
    classes > 1
}

/// # Safety
/// The context, call node, view, and non-null callee name are live through resolution.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_eval_bare_call(
    ctx: *mut KotlinContext,
    view: &CallView,
    site: &RawNode,
    name: Name,
) -> Type {
    // SAFETY: The resolver context keeps all borrowed values live.
    unsafe {
        if name.is_null() {
            return cbm_type_unknown();
        }

        let receiver = around_library_builders(
            known_qn(view.this_type),
            CStr::from_ptr(name),
        );
        if cbm_scope_contains(view.scope.cast(), name) {
            let target = cbm_scope_lookup_callable(view.scope.cast(), name);
            let bound = cbm_scope_lookup(view.scope.cast(), name);
            if !target.is_null() {
                cbm_kotlin_emit_bare_call(
                    ctx,
                    site,
                    target,
                    ffi_output::c_str(c"lsp_callable_alias"),
                    name,
                    0.98,
                );
                if !view.registry.is_null() {
                    let result = cbm_kotlin_bare_signature_return(
                        cbm_registry_lookup_func(view.registry, target),
                    );
                    if !result.is_null() {
                        return result;
                    }
                }
            }
            let binding = cbm_kotlin_bare_bound_call(bound);
            if !binding.returns.is_null() {
                return binding.returns;
            }
            // Unknown and callable values shadow methods. A known value without
            // invoke can yield to a method of the current receiver or the class around it.
            if binding.callable
                || binding.function
                || ![receiver.unwrap_or(ptr::null()), view.enclosing_class]
                    .into_iter()
                    .any(|owner| yields_to_member(ctx, owner, name, bound))
            {
                return cbm_type_unknown();
            }
        }

        let Some(this_qn) = receiver else {
            return cbm_type_unknown();
        };
        if let Some(result) = dispatch_receiver(ctx, site, this_qn, name) {
            return result;
        }
        // The receiver is that of a builder which does not show it. When the class of
        // the builder has the method too, no target is certain. Both are reported then:
        // the pass over one file knows only the class around the call, and two targets
        // for one call leave it open.
        if !this_qn.is_null() && *this_qn.cast::<u8>() == UNDECIDED {
            let builder = this_qn.add(1);
            if !method(ctx, builder, name).1.is_null() {
                if !view.enclosing_class.is_null()
                    && !method(ctx, view.enclosing_class, name).1.is_null()
                {
                    dispatch_receiver(ctx, site, builder, name);
                    dispatch_receiver(ctx, site, view.enclosing_class, name);
                }
                return cbm_type_unknown();
            }
        }

        let constructor = kotlin_resolve_class_name(ctx, name);
        let is_constructor = !constructor.is_null()
            && !view.registry.is_null()
            && is_class(ctx, constructor);
        let call = BorrowedNode::from_root(site);
        let arguments = argument_count(call);
        let outer = outer_objects(view.known_blocks);
        let mut known = vec![this_qn, view.enclosing_class];
        known.extend(&outer);
        let around = Around {
            known: &known,
            other: &|| has_other_receiver(call, outer.len()),
        };
        // An object further out comes after an extension of the nearest one.
        if !is_constructor && !outer.is_empty() && !(around.other)() {
            let function =
                called_function(ctx, CStr::from_ptr(name), arguments, &around);
            if !is_extension_of(ctx, CStr::from_ptr(name), function, this_qn) {
                let calls_property = |object| {
                    let call =
                        property_call(ctx, view.registry, object, name, site);
                    if call == PropertyCall::Yes {
                        let property =
                            kt_join_dot(view.arena.cast(), object, name);
                        reject_methods(ctx, site, property);
                    }
                    call != PropertyCall::No
                };
                if calls_property(this_qn) {
                    return cbm_type_unknown();
                }
                for &object in &outer {
                    let row = method_on(ctx, site, object, name);
                    if is_hidden(row, view.enclosing_class) {
                        reject(ctx, site, row);
                    } else if let Some(result) = call_method(ctx, site, row) {
                        return result;
                    }
                    if calls_property(object) {
                        return cbm_type_unknown();
                    }
                }
            }
        }
        if !is_constructor
            && !view.enclosing_class.is_null()
            && (this_qn.is_null()
                || CStr::from_ptr(this_qn)
                    != CStr::from_ptr(view.enclosing_class))
            && let Some(result) =
                dispatch_receiver(ctx, site, view.enclosing_class, name)
        {
            return result;
        }

        if !is_constructor {
            for companion in visible_companions(
                view.arena.cast(),
                view.registry,
                view.enclosing_class,
            ) {
                if let Some(result) =
                    dispatch_receiver(ctx, site, companion, name)
                {
                    return result;
                }
            }
        }

        let class = kotlin_resolve_class_name(ctx, name);
        let is_class =
            !class.is_null() && !view.registry.is_null() && is_class(ctx, class);
        // `IntCodec()` constructs no object `IntCodec`. It calls a function of this name.
        let may_construct = is_class
            && (has_constructor(ctx, class)
                || !kotlin_lookup_method(
                    ctx,
                    class,
                    ffi_output::c_str(c"invoke"),
                )
                .is_null());
        let function = if may_construct {
            ptr::null()
        } else {
            called_function(ctx, CStr::from_ptr(name), arguments, &around)
        };
        let takes_function = !function.is_null()
            && !cannot_take(ctx, function, arguments)
            && needs_no_other_receiver(
                ctx,
                CStr::from_ptr(name),
                arguments,
                function,
                &around,
            )
            && (!is_class
                || !is_built_in(CStr::from_ptr(class))
                || surely_takes(ctx, function, site));
        if is_class && !takes_function {
            let call = BorrowedNode::from_root(site);
            let target = constructor_target(ctx, class, call);
            // A function can have the name of a class, and the arguments decide.
            let (strategy, confidence) = if CStr::from_ptr(target.qualified)
                == CStr::from_ptr(class)
                && is_function_like_class(ctx, class, argument_count(call))
            {
                (c"lsp_kt_top_level", FUNCTION_LIKE_CLASS)
            } else {
                (c"lsp_kt_constructor", target.confidence)
            };
            // The pass over one file may not see the function. If it named the object, the
            // function of the other pass would count as a contradiction.
            if may_construct
                || !cbm_kotlin_navigation_is_object(view.registry, class)
            {
                cbm_kotlin_emit_bare_call(
                    ctx,
                    site,
                    target.qualified,
                    ffi_output::c_str(strategy),
                    ptr::null(),
                    confidence,
                );
            }
            return cbm_type_named(view.arena.cast(), class);
        }

        if !function.is_null() && cannot_take(ctx, function, arguments) {
            // The call means something that Mori does not know. The lookup by name
            // must not bring this function back.
            cbm_kotlin_emit_bare_call(
                ctx,
                site,
                function,
                ffi_output::c_str(c"lsp_kt_rejected"),
                ptr::null(),
                0.0,
            );
            return cbm_type_unknown();
        }
        if takes_function {
            // After `import a.show as display`, the call has another name than its target.
            let renamed = !CStr::from_ptr(function)
                .to_bytes()
                .rsplit(|&byte| byte == b'.')
                .next()
                .is_some_and(|leaf| leaf == CStr::from_ptr(name).to_bytes());
            let (strategy, alias) = if renamed {
                (c"lsp_import_alias", name)
            } else {
                (c"lsp_kt_top_level", ptr::null())
            };
            cbm_kotlin_emit_bare_call(
                ctx,
                site,
                function,
                ffi_output::c_str(strategy),
                alias,
                if is_class {
                    FUNCTION_LIKE_CLASS
                } else {
                    function_confidence(
                        ctx,
                        CStr::from_ptr(name),
                        arguments,
                        function,
                    )
                },
            );
            if !view.registry.is_null() {
                let result = cbm_kotlin_bare_signature_return(
                    cbm_registry_lookup_func(view.registry, function),
                );
                if !result.is_null() {
                    return result;
                }
            }
            if let Some(result) = stdlib_return(CStr::from_ptr(function)) {
                // An import of this name hides the library's `error`.
                if result == c"kotlin.Nothing"
                    && imports_other(ctx, CStr::from_ptr(name), function)
                {
                    return cbm_type_unknown();
                }
                return cbm_type_named(
                    view.arena.cast(),
                    ffi_output::c_str(result),
                );
            }
        }
        cbm_type_unknown()
    }
}
