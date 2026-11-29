//! Infer Java lambda parameter types and preserve generic carrier types.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::null;

use crate::go_eval::native::{
    Type, TypeView, cbm_type_builtin, cbm_type_unknown, view_type,
};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_method::{
    MethodReceiver, cbm_java_method_receiver, cbm_java_method_signature,
    map_like,
};
use crate::java_statement::{Scope, cbm_scope_bind, cbm_scope_push};
use crate::java_type_node::{
    JavaContext, cbm_ffi_mark_written, cbm_java_type_node_text,
    cbm_type_template,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{Arena, RegisteredFunc, cbm_arena_alloc};

unsafe extern "C" {
    fn cbm_java_resolve_lambda_body(ctx: *mut JavaContext, node: &RawNode);
}

pub(crate) fn sam_arity(name: &[u8]) -> Option<c_int> {
    match name {
        b"java.util.function.Supplier"
        | b"java.util.function.IntSupplier"
        | b"java.util.function.LongSupplier"
        | b"java.util.function.DoubleSupplier"
        | b"java.util.function.BooleanSupplier"
        | b"java.lang.Runnable"
        | b"java.util.concurrent.Callable" => Some(0),
        b"java.util.function.Function"
        | b"java.util.function.UnaryOperator"
        | b"java.util.function.Predicate"
        | b"java.util.function.Consumer"
        | b"java.util.function.IntFunction"
        | b"java.util.function.LongFunction"
        | b"java.util.function.DoubleFunction"
        | b"java.util.function.IntPredicate"
        | b"java.util.function.LongPredicate"
        | b"java.util.function.DoublePredicate"
        | b"java.util.function.IntConsumer"
        | b"java.util.function.LongConsumer"
        | b"java.util.function.DoubleConsumer"
        | b"java.util.function.ToIntFunction"
        | b"java.util.function.ToLongFunction"
        | b"java.util.function.ToDoubleFunction"
        | b"java.lang.Comparable" => Some(1),
        b"java.util.function.BiFunction"
        | b"java.util.function.BinaryOperator"
        | b"java.util.function.BiPredicate"
        | b"java.util.function.BiConsumer"
        | b"java.util.Comparator" => Some(2),
        _ => None,
    }
}

/// # Safety
///
/// A non-null interface name borrows a terminated C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_sam_arity(name: *const c_char) -> c_int {
    if name.is_null() {
        return -1;
    }
    // SAFETY: The native caller lends this string for the lookup.
    sam_arity(unsafe { CStr::from_ptr(name) }.to_bytes()).unwrap_or(-1)
}

enum Parameters<'a> {
    Heuristic([Type; 2]),
    Sam { name: &'a [u8], args: [Type; 2] },
}

impl Parameters<'_> {
    // The caller keeps the native arena and argument types live.
    unsafe fn parameter(&self, arena: *mut Arena, index: usize) -> Type {
        let (name, args) = match self {
            Self::Heuristic(args) => return args[usize::from(index != 0)],
            Self::Sam { name, args } => (*name, args),
        };
        let arg = match name {
            b"java.util.function.Function"
            | b"java.util.function.UnaryOperator"
            | b"java.util.function.Predicate"
            | b"java.util.function.Consumer"
            | b"java.util.function.IntFunction"
            | b"java.util.function.LongFunction"
            | b"java.util.function.DoubleFunction"
            | b"java.util.function.ToIntFunction"
            | b"java.util.function.ToLongFunction"
            | b"java.util.function.ToDoubleFunction"
            | b"java.lang.Comparable"
                if index == 0 =>
            {
                args[0]
            }
            b"java.util.function.BiFunction"
            | b"java.util.function.BiPredicate"
            | b"java.util.function.BiConsumer"
            | b"java.util.function.BinaryOperator"
                if index < 2 =>
            {
                args[index]
            }
            b"java.util.Comparator" if index < 2 => args[0],
            // SAFETY: The constructor copies a static primitive name into
            // the live native arena.
            b"java.util.function.IntPredicate"
            | b"java.util.function.IntConsumer" => unsafe {
                cbm_type_builtin(arena.cast(), c"int".as_ptr())
            },
            b"java.util.function.LongPredicate"
            | b"java.util.function.LongConsumer" => unsafe {
                cbm_type_builtin(arena.cast(), c"long".as_ptr())
            },
            b"java.util.function.DoublePredicate"
            | b"java.util.function.DoubleConsumer" => unsafe {
                cbm_type_builtin(arena.cast(), c"double".as_ptr())
            },
            _ => null(),
        };
        if arg.is_null() {
            // SAFETY: The unknown type is a native singleton.
            unsafe { cbm_type_unknown() }
        } else {
            arg
        }
    }
}

// The caller keeps the native type and template arguments live.
unsafe fn first_two(ty: &MethodReceiver) -> [Type; 2] {
    let mut args = [null(); 2];
    if !ty.args.is_null() && ty.arg_count > 0 {
        for (index, arg) in
            args.iter_mut().take(ty.arg_count as usize).enumerate()
        {
            // SAFETY: The argument count bounds the native array.
            *arg = unsafe { *ty.args.add(index) };
        }
    }
    args
}

fn heuristic(
    owner: &[u8],
    method: &[u8],
    count: c_int,
    args: [Type; 2],
) -> Option<[Type; 2]> {
    if matches!(
        method,
        b"forEach"
            | b"filter"
            | b"map"
            | b"flatMap"
            | b"peek"
            | b"removeIf"
            | b"anyMatch"
            | b"allMatch"
            | b"noneMatch"
            | b"takeWhile"
            | b"dropWhile"
            | b"ifPresent"
            | b"ifPresentOrElse"
            | b"mapToInt"
            | b"mapToLong"
            | b"mapToDouble"
    ) {
        // The original generic forEach rule takes precedence for maps too.
        return Some([args[0], null()]);
    }
    if count >= 2 && map_like(owner) {
        if matches!(
            method,
            b"replaceAll" | b"compute" | b"computeIfPresent" | b"merge"
        ) {
            return Some(args);
        }
        if method == b"computeIfAbsent" {
            return Some([args[0], null()]);
        }
    }
    (method == b"sort").then_some([args[0], args[0]])
}

/// # Safety
///
/// C lends the file context, its arena and scope slot, the live call node,
/// and any registry function or receiver type used for inference.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_bind_lambda_args(
    ctx: *mut JavaContext,
    arena: *mut Arena,
    scope: *mut Scope,
    call: &RawNode,
    resolved: *const RegisteredFunc,
    receiver: Type,
) -> u32 {
    // SAFETY: The context, tree, types, and scope slot stay live during
    // inference and nested call resolution. Use the raw scope slot because
    // nested callbacks also access it.
    unsafe {
        let call = BorrowedNode::from_root(call);
        let Some(arguments) = call.field(c"arguments") else {
            return 0;
        };
        let signature = match view_type(cbm_java_method_signature(resolved)) {
            TypeView::Function(signature) => Some(signature),
            _ => None,
        };
        let mut expected_types = signature
            .into_iter()
            .flat_map(|signature| signature.params());
        let receiver = cbm_java_method_receiver(receiver);
        let recv_args = first_two(&receiver);
        let text =
            |node: BorrowedNode<'_>| cbm_java_type_node_text(ctx, node.as_raw());
        let method = call.field(c"name").map_or(null(), text);
        let mut handled = 0;

        for (index, lambda) in arguments.named_children().take(32).enumerate() {
            let expected = expected_types.next();
            if lambda.kind() != c"lambda_expression" {
                continue;
            }
            let parameters = if let Some(expected) = expected {
                let functional = cbm_java_method_receiver(expected);
                if functional.qn.is_null() {
                    continue;
                }
                let name = CStr::from_ptr(functional.qn).to_bytes();
                let Some(arity) = sam_arity(name) else {
                    continue;
                };
                let mut args = first_two(&functional);
                if functional.arg_count == 0
                    && receiver.arg_count > 0
                    && (arity == 1
                        || matches!(
                            name,
                            b"java.util.function.BiFunction"
                                | b"java.util.function.BiConsumer"
                        ))
                {
                    args[0] = recv_args[0];
                    if arity == 2 && receiver.arg_count >= 2 {
                        args[1] = recv_args[1];
                    }
                }
                Parameters::Sam { name, args }
            } else {
                if receiver.qn.is_null()
                    || method.is_null()
                    || receiver.args.is_null()
                    || receiver.arg_count <= 0
                {
                    continue;
                }
                let Some(parameters) = heuristic(
                    CStr::from_ptr(receiver.qn).to_bytes(),
                    CStr::from_ptr(method).to_bytes(),
                    receiver.arg_count,
                    recv_args,
                ) else {
                    continue;
                };
                Parameters::Heuristic(parameters)
            };
            let Some(body) = lambda.field(c"body") else {
                continue;
            };
            let saved = *scope;
            *scope = cbm_scope_push(arena, saved);
            if let Some(list) = lambda.field(c"parameters") {
                match list.kind().to_bytes() {
                    b"identifier" => {
                        let name = text(list);
                        if !name.is_null() {
                            cbm_scope_bind(
                                *scope,
                                name,
                                parameters.parameter(arena, 0),
                            );
                        }
                    }
                    b"inferred_parameters" | b"formal_parameters" => {
                        let mut index = 0;
                        for parameter in list.named_children() {
                            let (name, declared) =
                                match parameter.kind().to_bytes() {
                                    b"identifier" => (text(parameter), None),
                                    b"formal_parameter" => (
                                        parameter
                                            .field(c"name")
                                            .map_or(null(), text),
                                        parameter.field(c"type"),
                                    ),
                                    _ => continue,
                                };
                            let ty = declared.map_or_else(
                                || parameters.parameter(arena, index),
                                |ty| {
                                    cbm_java_eval_expression_action(
                                        ctx,
                                        ty.as_raw(),
                                        Action::ParseType as c_int,
                                    )
                                },
                            );
                            if !name.is_null() {
                                cbm_scope_bind(
                                    *scope,
                                    name,
                                    if ty.is_null() {
                                        cbm_type_unknown()
                                    } else {
                                        ty
                                    },
                                );
                                index += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
            cbm_java_resolve_lambda_body(ctx, body.as_raw());
            *scope = saved;
            handled |= 1 << index;
        }
        handled
    }
}

/// # Safety
///
/// The caller lends the arena, return type, and any native receiver
/// argument array and C strings for the duration of propagation.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_propagate_template(
    arena: *mut Arena,
    receiver: *const c_char,
    method: *const c_char,
    args: *const Type,
    count: c_int,
    result: Type,
) -> Type {
    // SAFETY: The native type and its name are live. The count bounds the
    // arguments and the constructor copies the initialized output pointer.
    unsafe {
        let TypeView::Named(name) = view_type(result) else {
            return result;
        };
        if args.is_null() || count <= 0 {
            return result;
        }
        let preserve_first = matches!(
            name.to_bytes(),
            b"java.util.stream.Stream"
                | b"java.util.Iterator"
                | b"java.util.ListIterator"
                | b"java.util.Spliterator"
                | b"java.util.Optional"
                | b"java.util.List"
                | b"java.util.Set"
                | b"java.util.Collection"
                | b"java.lang.Iterable"
                | b"java.util.Queue"
                | b"java.util.Deque"
        );
        if !preserve_first
            && (receiver.is_null()
                || count < 2
                || !map_like(CStr::from_ptr(receiver).to_bytes()))
        {
            return result;
        }
        let arguments =
            cbm_arena_alloc(arena, 2 * size_of::<Type>()).cast::<Type>();
        if arguments.is_null() {
            return result;
        }
        let (target, index) = if preserve_first {
            (name, 0)
        } else {
            if method.is_null() {
                return result;
            }
            match CStr::from_ptr(method).to_bytes() {
                b"keySet" => (c"java.util.Set", 0),
                b"values" => (c"java.util.Collection", 1),
                _ => return result,
            }
        };
        arguments.write(*args.add(index));
        arguments.add(1).write(null());
        cbm_ffi_mark_written(arguments.cast(), 2 * size_of::<Type>());
        cbm_type_template(arena.cast(), target.as_ptr(), arguments, 1)
    }
}
