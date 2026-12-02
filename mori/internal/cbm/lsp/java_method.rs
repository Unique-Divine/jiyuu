//! Evaluate Java method-call types through the native registry.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::null;

use crate::go_eval::native::{
    Type, TypeView, cbm_type_unknown, view_template, view_type,
};
use crate::java_access::{LookupView, STATIC_IMPORT, cbm_type_is_unknown};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_lambda::cbm_java_propagate_template;
use crate::java_type_name::cbm_java_type_import_row;
use crate::java_type_node::{
    JavaContext, cbm_java_named_type_name, cbm_java_type_node_text,
    java_resolve_type_name,
};
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{RegisteredFunc, cbm_arena_strndup};

pub(crate) struct MethodReceiver {
    pub(crate) qn: *const c_char,
    pub(crate) args: *const Type,
    pub(crate) arg_count: c_int,
    is_template: bool,
}

unsafe extern "C" {
    pub(crate) fn java_lookup_method(
        ctx: *mut JavaContext,
        class_qn: *const c_char,
        name: *const c_char,
        arity: c_int,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_java_method_signature(
        function: *const RegisteredFunc,
    ) -> Type;
}

/// The caller keeps the receiver type and its children live.
pub(crate) unsafe fn method_receiver(ty: Type) -> MethodReceiver {
    // SAFETY: The receiver is a native type borrowed during method lookup.
    unsafe {
        if let Some(template) = view_template(ty) {
            return MethodReceiver {
                qn: template.name,
                args: template.args,
                arg_count: template.count,
                is_template: true,
            };
        }
        MethodReceiver {
            qn: match view_type(ty) {
                TypeView::Named(name) => name.as_ptr(),
                _ => null(),
            },
            args: null(),
            arg_count: 0,
            is_template: false,
        }
    }
}

pub(crate) fn map_like(qn: &[u8]) -> bool {
    matches!(
        qn,
        b"java.util.Map"
            | b"java.util.HashMap"
            | b"java.util.TreeMap"
            | b"java.util.LinkedHashMap"
            | b"java.util.concurrent.ConcurrentHashMap"
            | b"java.util.concurrent.ConcurrentMap"
    )
}

fn generic_argument(owner: &[u8], method: &[u8], count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if matches!(
        owner,
        b"java.util.List"
            | b"java.util.ArrayList"
            | b"java.util.LinkedList"
            | b"java.util.Vector"
            | b"java.util.Stack"
            | b"java.util.Set"
            | b"java.util.HashSet"
            | b"java.util.TreeSet"
            | b"java.util.LinkedHashSet"
            | b"java.util.Collection"
            | b"java.lang.Iterable"
            | b"java.util.Iterator"
            | b"java.util.ListIterator"
            | b"java.util.Optional"
            | b"java.util.stream.Stream"
            | b"java.util.Queue"
            | b"java.util.Deque"
            | b"java.util.ArrayDeque"
            | b"java.util.PriorityQueue"
    ) && matches!(
        method,
        b"get"
            | b"set"
            | b"remove"
            | b"next"
            | b"peek"
            | b"poll"
            | b"element"
            | b"first"
            | b"last"
            | b"getFirst"
            | b"getLast"
            | b"removeFirst"
            | b"removeLast"
            | b"orElse"
            | b"orElseGet"
            | b"orElseThrow"
            | b"findFirst"
            | b"findAny"
            | b"min"
            | b"max"
            | b"reduce"
    ) {
        return Some(0);
    }
    if count >= 2
        && map_like(owner)
        && matches!(
            method,
            b"get"
                | b"put"
                | b"remove"
                | b"getOrDefault"
                | b"putIfAbsent"
                | b"computeIfAbsent"
                | b"compute"
                | b"merge"
        )
    {
        return Some(1);
    }
    match (owner, method) {
        (b"java.util.Map.Entry", b"getKey") if count >= 2 => Some(0),
        (b"java.util.Map.Entry", b"getValue" | b"setValue") if count >= 2 => {
            Some(1)
        }
        (
            b"java.util.function.Function" | b"java.util.function.BiFunction",
            b"apply",
        ) => Some(count - 1),
        (b"java.util.function.Supplier", b"get") => Some(0),
        _ => None,
    }
}

unsafe fn return_type(function: *const RegisteredFunc) -> Type {
    // SAFETY: A registered function and its signature stay live in the registry.
    unsafe {
        if let TypeView::Function(signature) =
            view_type(cbm_java_method_signature(function))
            && !signature.returns.is_null()
            && !(*signature.returns).is_null()
        {
            return *signature.returns;
        }
        cbm_type_unknown()
    }
}

unsafe fn substitute(
    receiver: &MethodReceiver,
    method: &CStr,
    fallback: Type,
) -> Type {
    // SAFETY: The receiver's name and argument list are borrowed from the
    // native type. The substitution table only yields in-bounds indices.
    unsafe {
        let name = cbm_java_named_type_name(fallback);
        if name.is_null()
            || CStr::from_ptr(name) != c"java.lang.Object"
            || receiver.args.is_null()
            || receiver.arg_count <= 0
        {
            return fallback;
        }
        let owner = CStr::from_ptr(receiver.qn).to_bytes();
        let Some(index) = generic_argument(
            owner,
            method.to_bytes(),
            receiver.arg_count as usize,
        ) else {
            return fallback;
        };
        let argument = *receiver.args.add(index);
        if argument.is_null() {
            fallback
        } else {
            argument
        }
    }
}

/// # Safety
///
/// C lends a live context, its lookup view, and a non-null node in its tree.
/// A non-null superclass name is borrowed from the context.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_eval_method_invocation(
    ctx: *mut JavaContext,
    node: &RawNode,
    view: &LookupView,
    super_qn: *const c_char,
) -> Type {
    // SAFETY: Tree nodes, registry rows, and scope bindings stay live during
    // evaluation. Import iteration maintains the index without moving rows.
    unsafe {
        let node = BorrowedNode::from_root(node);
        let Some(name_node) = node.field(c"name") else {
            return cbm_type_unknown();
        };
        let name = cbm_java_type_node_text(ctx, name_node.as_raw());
        if name.is_null() {
            return cbm_type_unknown();
        }
        let arity = node
            .field(c"arguments")
            .map_or(0, |args| args.named_child_count() as c_int);
        let lookup = |owner| java_lookup_method(ctx, owner, name, arity);
        let Some(object) = node.field(c"object") else {
            let function = lookup(view.class_qn);
            if !function.is_null() {
                return return_type(function);
            }
            let method = CStr::from_ptr(name);
            let mut row = cbm_java_type_import_row(ctx, name, -1);
            while row >= 0 {
                let index = row as usize;
                if *view.import_kinds.add(index) == STATIC_IMPORT
                    && CStr::from_ptr(*view.import_names.add(index)) == method
                {
                    let target = *view.import_targets.add(index);
                    if !target.is_null()
                        && let Some(dot) = CStr::from_ptr(target)
                            .to_bytes()
                            .iter()
                            .rposition(|&b| b == b'.')
                    {
                        let owner =
                            cbm_arena_strndup(view.arena.cast(), target, dot);
                        let function = lookup(owner);
                        if !function.is_null() {
                            return return_type(function);
                        }
                    }
                }
                row = cbm_java_type_import_row(ctx, name, row);
            }
            return cbm_type_unknown();
        };

        if object.kind() == c"super" {
            let owner = if super_qn.is_null() {
                c"java.lang.Object".as_ptr()
            } else {
                super_qn
            };
            return return_type(lookup(owner));
        }
        if object.kind() == c"identifier" {
            let object_name = cbm_java_type_node_text(ctx, object.as_raw());
            if !object_name.is_null() {
                let owner = java_resolve_type_name(ctx, object_name);
                if !owner.is_null()
                    && cbm_type_is_unknown(cbm_scope_lookup(
                        view.scope.cast(),
                        object_name,
                    ))
                {
                    let function = lookup(owner);
                    if !function.is_null() {
                        return return_type(function);
                    }
                }
            }
        }

        let ty = cbm_java_eval_expression_action(
            ctx,
            object.as_raw(),
            Action::Evaluate as c_int,
        );
        let receiver = method_receiver(ty);
        let function = lookup(receiver.qn);
        let result = return_type(function);
        if function.is_null() || !receiver.is_template {
            return result;
        }
        let result = substitute(&receiver, CStr::from_ptr(name), result);
        cbm_java_propagate_template(
            view.arena.cast(),
            receiver.qn,
            name,
            receiver.args,
            receiver.arg_count,
            result,
        )
    }
}
