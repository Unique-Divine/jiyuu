//! Resolve Kotlin methods and properties reached through a receiver.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::ffi_output::c_str;
use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::kotlin_bare_call::{
    PropertyCall, cbm_kotlin_bare_signature_return, cbm_kotlin_emit_bare_call,
    property_call,
};
use crate::kotlin_call_dispatch::navigation_member;
use crate::kotlin_companion::companion;
use crate::kotlin_constructors::{KnownArguments, constructor_target};
use crate::kotlin_cross_def::cross_field_qn;
use crate::kotlin_expression_nodes::{
    cbm_kotlin_registered_func_qn, kotlin_lookup_method, kt_type_qn_of,
};
use crate::kotlin_member_lookup::{
    cbm_kotlin_lookup_property_type, kt_join_dot,
};
use crate::kotlin_method_returns::cbm_kotlin_stdlib_method_return_type;
use crate::kotlin_names::{
    call_return, callee, cbm_kotlin_function_name, is_class, member_for,
    own_extension, reject, reject_methods,
};
use crate::kotlin_trailing_lambda::argument_count;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
    kotlin_resolve_class_name,
};
use crate::native_hash_table::HashTable;
use crate::native_scope::cbm_scope_contains;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_registry_lookup_method,
};

type Name = *const c_char;

#[repr(C)]
struct Navigation {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    fields: *const HashTable,
    class: Name,
    super_class: Name,
    it_type: *const Type,
    scope: *const c_void,
    /// The place is in the arguments or lambda of a call that another call follows.
    in_callee: bool,
}

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_navigation_is_object(
        registry: *const TypeRegistry,
        owner: Name,
    ) -> bool;
    fn cbm_kotlin_navigation_delegate(
        ctx: *mut KotlinContext,
        member: Name,
        owner: Name,
        expr: &RawNode,
        selector: &RawNode,
    );
    fn cbm_kotlin_emit_navigation_property(
        ctx: *mut KotlinContext,
        owner: Name,
        target: Name,
        selector: &RawNode,
    );
}

unsafe fn qualified(function: *const RegisteredFunc) -> Name {
    if function.is_null() {
        return ptr::null();
    }
    // SAFETY: The resolver borrows this row from the native registry.
    unsafe { cbm_kotlin_registered_func_qn(function) }
}

/// Whether the receiver of a call names the class `owner`, and is no value of its type.
unsafe fn names_class(
    ctx: *mut KotlinContext,
    view: &Navigation,
    receiver: BorrowedNode<'_>,
    owner: Name,
) -> bool {
    // `app.Plain` and `Plain` both end with the name of the class.
    let name = match receiver.kind().to_bytes() {
        b"simple_identifier" | b"identifier" => receiver,
        b"navigation_expression" => match navigation_member(receiver) {
            Some(member) => member,
            None => return false,
        },
        _ => return false,
    };
    // `holder.Plain` is a property of the value `holder`.
    let mut first = receiver;
    while first.kind() == c"navigation_expression" {
        match first.named_child(0) {
            Some(child) => first = child,
            None => return false,
        }
    }
    if !matches!(
        first.kind().to_bytes(),
        b"simple_identifier" | b"identifier"
    ) {
        return false;
    }
    // SAFETY: The resolver lends the live nodes, scope and names.
    unsafe {
        let text = cbm_kotlin_type_node_text(ctx, name.as_raw());
        let start = cbm_kotlin_type_node_text(ctx, first.as_raw());
        if text.is_null()
            || start.is_null()
            || cbm_scope_contains(view.scope.cast(), start)
        {
            return false;
        }
        let class = CStr::from_ptr(owner);
        if name.same_as(receiver) {
            // An import can give the class another name.
            let named = kotlin_resolve_class_name(ctx, text);
            return !named.is_null() && CStr::from_ptr(named) == class;
        }
        let text = CStr::from_ptr(text).to_bytes();
        class.to_bytes().rsplit(|&byte| byte == b'.').next() == Some(text)
    }
}

fn is_library(qn: &CStr) -> bool {
    let qn = qn.to_bytes();
    qn.starts_with(b"kotlin.") || qn.starts_with(b"java.")
}

unsafe fn signature_return(function: *const RegisteredFunc) -> Type {
    // SAFETY: The resolver borrows a method row from the registry.
    unsafe {
        let ty = cbm_kotlin_bare_signature_return(function);
        if ty.is_null() { cbm_type_unknown() } else { ty }
    }
}

unsafe fn emit(
    ctx: *mut KotlinContext,
    site: &RawNode,
    target: Name,
    strategy: &CStr,
    confidence: f32,
) {
    // SAFETY: The resolver lends the live site, context, and target.
    unsafe {
        cbm_kotlin_emit_bare_call(
            ctx,
            site,
            target,
            c_str(strategy),
            ptr::null(),
            confidence,
        )
    }
}

/// # Safety
/// The context, its registry and property map, and both syntax nodes are live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_evaluate_navigation(
    ctx: *mut KotlinContext,
    view: &Navigation,
    node: &RawNode,
    site: &RawNode,
) -> Type {
    // SAFETY: The caller keeps the context, source, and tree live across callbacks.
    unsafe {
        let navigation = BorrowedNode::from_root(node);
        if navigation.named_child_count() < 2 {
            return cbm_type_unknown();
        }
        let Some(receiver) =
            navigation.indexed_children().find(|child| child.is_named())
        else {
            return cbm_type_unknown();
        };
        let Some(selector) = navigation_member(navigation) else {
            return cbm_type_unknown();
        };
        let member = cbm_kotlin_type_node_text(ctx, selector.as_raw());
        if member.is_null() {
            return cbm_type_unknown();
        }
        let receiver_kind = receiver.kind().to_bytes();
        let arguments = argument_count(BorrowedNode::from_root(site));
        if receiver_kind == b"super_expression" {
            if !view.super_class.is_null() {
                let target = qualified(member_for(
                    ctx,
                    view.super_class,
                    member,
                    arguments,
                    site,
                ));
                if !target.is_null() {
                    emit(ctx, site, target, c"lsp_kt_super", 0.75);
                }
            }
            return cbm_type_unknown();
        }
        if receiver_kind == b"this_expression" {
            if !view.class.is_null() {
                let method = callee(ctx, view.class, member, arguments, site);
                let target = qualified(method);
                if !target.is_null() {
                    emit(ctx, site, target, c"lsp_kt_this", 0.70);
                    return signature_return(method);
                }
                cbm_kotlin_navigation_delegate(
                    ctx,
                    member,
                    view.class,
                    node,
                    selector.as_raw(),
                );
                let property = cbm_kotlin_lookup_property_type(
                    view.registry,
                    view.class,
                    member,
                );
                if !cbm_type_is_unknown(property) {
                    return property;
                }
            }
            return cbm_type_unknown();
        }

        let object = cbm_kotlin_eval_expression_type(ctx, receiver.as_raw());
        let owner = kt_type_qn_of(object);
        if !owner.is_null() && !view.registry.is_null() {
            // `Plain.make()` means the companion of the class, never a method of it.
            let companion = if names_class(ctx, view, receiver, owner) {
                companion(view.arena.cast(), view.registry, owner)
            } else {
                None
            };
            if let Some(companion) = companion
                && !kotlin_lookup_method(ctx, companion, member).is_null()
            {
                let method = callee(ctx, companion, member, arguments, site);
                let target = qualified(method);
                if target.is_null() {
                    return cbm_type_unknown();
                }
                emit(ctx, site, target, c"lsp_kt_static", 0.80);
                return signature_return(method);
            }
            let mut method = if companion.is_some() {
                ptr::null()
            } else {
                callee(ctx, owner, member, arguments, site)
            };
            let mut target = qualified(method);
            let found = kotlin_lookup_method(ctx, owner, member);
            if method.is_null() && !found.is_null() {
                // No method of this name takes the arguments, or it needs an object.
                if companion.is_some() {
                    reject(ctx, site, found);
                }
                return cbm_type_unknown();
            }
            // The registry finds any extension of the class. The imports decide which one
            // the file sees.
            if !target.is_null()
                && (is_library(CStr::from_ptr(target))
                    || !cbm_kotlin_function_name(method).extension_of.is_null())
                && let Some(arguments) = arguments
            {
                let own = own_extension(
                    ctx,
                    CStr::from_ptr(owner),
                    CStr::from_ptr(member),
                    arguments,
                );
                if !own.is_null() {
                    method = own;
                    target = qualified(own);
                }
            }
            if !target.is_null() {
                // Member QNs nest under the receiver; extension QNs do not.
                let nested = CStr::from_ptr(target)
                    .to_bytes()
                    .strip_prefix(CStr::from_ptr(owner).to_bytes())
                    .is_some_and(|suffix| suffix.starts_with(b"."));
                let mut strategy = if !nested {
                    c"lsp_kt_extension"
                } else if cbm_kotlin_navigation_is_object(view.registry, owner) {
                    c"lsp_kt_static"
                } else {
                    c"lsp_kt_method"
                };
                if matches!(receiver_kind, b"identifier" | b"simple_identifier")
                {
                    let text = cbm_kotlin_type_node_text(ctx, receiver.as_raw());
                    if !text.is_null() && CStr::from_ptr(text) == c"it" {
                        strategy = c"lsp_kt_lambda_it";
                    }
                }
                emit(ctx, site, target, strategy, 0.90);
                let declared = call_return(ctx, method, site);
                if !declared.is_null() {
                    return declared;
                }
                let guess = cbm_kotlin_stdlib_method_return_type(
                    view.arena.cast(),
                    owner,
                    member,
                    target,
                );
                return if cbm_type_is_unknown(guess) {
                    cbm_type_unknown()
                } else {
                    guess
                };
            }

            let class = kt_join_dot(view.arena.cast(), owner, member);
            let called =
                BorrowedNode::from_root(site).kind() == c"call_expression";
            if !called && companion.is_some() && is_class(ctx, class) {
                // `Plain.Companion`, or another object in the class.
                return cbm_type_named(view.arena.cast(), class);
            }
            // `Out.Dog()` makes a nested class.
            if called && is_class(ctx, class) {
                let target = constructor_target(
                    ctx,
                    class,
                    BorrowedNode::from_root(site),
                );
                emit(
                    ctx,
                    site,
                    target.qualified,
                    c"lsp_kt_constructor",
                    target.confidence,
                );
                return cbm_type_named(view.arena.cast(), class);
            }

            cbm_kotlin_navigation_delegate(
                ctx,
                member,
                owner,
                node,
                selector.as_raw(),
            );
            let call = if called {
                property_call(ctx, view.registry, owner, member, site)
            } else {
                PropertyCall::No
            };
            // An extension, such as `fun Int.mark()`. A property that takes the call comes
            // before one that does not.
            let own = arguments.map_or(ptr::null(), |arguments| {
                own_extension(
                    ctx,
                    CStr::from_ptr(owner),
                    CStr::from_ptr(member),
                    arguments,
                )
            });
            if !own.is_null()
                && (call != PropertyCall::Yes
                    || KnownArguments::new(ctx, BorrowedNode::from_root(site))
                        .fit(own))
            {
                emit(ctx, site, qualified(own), c"lsp_kt_extension", 0.90);
                return signature_return(own);
            }
            if call == PropertyCall::Yes {
                let property = kt_join_dot(view.arena.cast(), owner, member);
                reject_methods(ctx, site, property);
            }
            let property =
                cbm_kotlin_lookup_property_type(view.registry, owner, member);
            if !cbm_type_is_unknown(property) {
                // Only value reads claim the member span. A call owns its full site.
                if navigation.same_as(BorrowedNode::from_root(site)) {
                    let mut target = cross_field_qn(view.fields, owner, member);
                    if target.is_null() {
                        target = kt_join_dot(view.arena.cast(), owner, member);
                    }
                    cbm_kotlin_emit_navigation_property(
                        ctx,
                        owner,
                        target,
                        selector.as_raw(),
                    );
                }
                return property;
            }

            let target = qualified(cbm_registry_lookup_method(
                view.registry,
                owner,
                member,
            ));
            if !target.is_null() {
                emit(ctx, site, target, c"lsp_kt_extension", 0.85);
                return cbm_type_unknown();
            }
            // The library functions that return the object itself.
            if called
                && matches!(
                    CStr::from_ptr(member).to_bytes(),
                    b"also" | b"apply" | b"takeIf" | b"takeUnless"
                )
            {
                return object;
            }
        }

        if !(*view.it_type).is_null() && receiver_kind == b"identifier" {
            let text = cbm_kotlin_type_node_text(ctx, receiver.as_raw());
            if !text.is_null() && CStr::from_ptr(text) == c"it" {
                let owner = kt_type_qn_of(*view.it_type);
                if !owner.is_null() {
                    let target =
                        qualified(kotlin_lookup_method(ctx, owner, member));
                    if !target.is_null() {
                        emit(ctx, site, target, c"lsp_kt_lambda_it", 0.78);
                        return cbm_type_unknown();
                    }
                }
            }
        }

        // In a callee, a receiver without a type is left to the lookup by name. It can know
        // the class from the name of the receiver, and `Any` would hide that.
        if !(view.in_callee && owner.is_null())
            && matches!(
                CStr::from_ptr(member).to_bytes(),
                b"toString" | b"equals" | b"hashCode"
            )
        {
            let target =
                kt_join_dot(view.arena.cast(), c_str(c"kotlin.Any"), member);
            emit(ctx, site, target, c"lsp_kt_any", 0.65);
        }
        cbm_type_unknown()
    }
}
