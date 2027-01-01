//! Ordered argument typing for TypeScript overload selection.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::Type;
use crate::native_tree::RawNode;
use crate::native_type_registry::{RegisteredFunc, TypeRegistry};
use crate::native_type_registry::{
    cbm_arena_strndup, cbm_registry_lookup_method_by_args,
};
use crate::ts_type_text::ffi::mark_written;

type Target = *const RegisteredFunc;

unsafe extern "C" {
    fn ts_eval_expr_type(ctx: *mut c_void, node: RawNode) -> Type;
    fn cbm_registry_lookup_method_by_types(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        name: *const c_char,
        types: *const Type,
        count: c_int,
    ) -> Target;
    fn cbm_registry_lookup_symbol_by_args(
        registry: *const TypeRegistry,
        module: *const c_char,
        name: *const c_char,
        count: c_int,
    ) -> Target;
    fn cbm_registry_lookup_symbol_by_types(
        registry: *const TypeRegistry,
        module: *const c_char,
        name: *const c_char,
        types: *const Type,
        count: c_int,
    ) -> Target;
}

const MAX_TYPED_ARGUMENTS: usize = 16;

struct Arguments {
    count: c_int,
    types: [Type; MAX_TYPED_ARGUMENTS],
}

impl Arguments {
    unsafe fn evaluate(ctx: *mut c_void, args: RawNode) -> Self {
        let mut types = [null(); MAX_TYPED_ARGUMENTS];
        // SAFETY: C lends a tree through the resolver call or supplies a null node.
        let count = if args.is_null() {
            0
        } else {
            unsafe { args.named_child_count() as c_int }
        };
        if Self::uses_types(count) {
            // SAFETY: The argument node and context stay live through expression evaluation.
            let children = (0..count as u32)
                .filter_map(|index| unsafe { args.named_child(index) });
            for (slot, child) in types.iter_mut().zip(children) {
                *slot = unsafe { ts_eval_expr_type(ctx, child) };
            }
        }
        Self { count, types }
    }

    fn uses_types(count: c_int) -> bool {
        (1..=MAX_TYPED_ARGUMENTS as c_int).contains(&count)
    }
}

/// # Safety
/// C lends the live registry, resolved method row, names, and argument node.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_method_overload(
    ctx: *mut c_void,
    registry: *const TypeRegistry,
    fallback: Target,
    receiver: *const c_char,
    name: *const c_char,
    args: RawNode,
) -> Target {
    if fallback.is_null() || receiver.is_null() {
        return fallback;
    }
    // SAFETY: C keeps the registry, names, and tree live for selection and evaluation.
    unsafe {
        let args = Arguments::evaluate(ctx, args);
        let selected = if Arguments::uses_types(args.count) {
            mark_written(&args.types);
            cbm_registry_lookup_method_by_types(
                registry,
                receiver,
                name,
                args.types.as_ptr(),
                args.count,
            )
        } else {
            cbm_registry_lookup_method_by_args(
                registry, receiver, name, args.count,
            )
        };
        if selected.is_null() {
            fallback
        } else {
            selected
        }
    }
}

/// # Safety
/// C lends the live registry, arena, names, and argument node.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_symbol_overload(
    ctx: *mut c_void,
    arena: *mut c_void,
    registry: *const TypeRegistry,
    module: *const c_char,
    name: *const c_char,
    args: RawNode,
) -> Target {
    if registry.is_null() || module.is_null() || name.is_null() {
        return null();
    }
    // SAFETY: C keeps the registry, names, and tree live for selection and evaluation.
    unsafe {
        let args = Arguments::evaluate(ctx, args);
        if Arguments::uses_types(args.count) {
            mark_written(&args.types);
        }
        let lookup = |module: *const c_char| {
            if Arguments::uses_types(args.count) {
                let selected = cbm_registry_lookup_symbol_by_types(
                    registry,
                    module,
                    name,
                    args.types.as_ptr(),
                    args.count,
                );
                if !selected.is_null() {
                    return selected;
                }
            }
            cbm_registry_lookup_symbol_by_args(
                registry, module, name, args.count,
            )
        };
        // `within.ts` can have a function `within`. Only without one is the
        // last part of `module` the symbol itself.
        let target = lookup(module);
        if !target.is_null() {
            return target;
        }
        CStr::from_ptr(module)
            .to_bytes()
            .strip_suffix(CStr::from_ptr(name).to_bytes())
            .and_then(|prefix| prefix.strip_suffix(b"."))
            .filter(|prefix| !prefix.is_empty())
            .map_or(target, |prefix| {
                lookup(
                    cbm_arena_strndup(arena.cast(), module, prefix.len())
                        .cast_const(),
                )
            })
    }
}
