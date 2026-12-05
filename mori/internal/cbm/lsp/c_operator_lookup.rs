//! C++ operator candidates from the native registry.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::{self, null};

use crate::c_member_lookup::{FunctionRow, type_name};
use crate::ffi_output::c_str;
use crate::go_eval::native::{TYPE_FUNC, Type};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_sprintf,
    cbm_registry_lookup_method_by_args,
};
use crate::ts_relater::terminated;

type Name = *const c_char;
type Function = *const RegisteredFunc;
type Visit = unsafe extern "C" fn(*mut c_void, Function) -> bool;

impl FunctionRow {
    fn params(&self) -> Option<*const Type> {
        // SAFETY: The signature is borrowed from the registry, and the tag
        // identifies the active member of the type union.
        unsafe {
            let signature = self.signature.as_ref()?;
            if signature.kind == TYPE_FUNC {
                Some(signature.data.signature.params)
            } else {
                None
            }
        }
    }

    fn arity(&self) -> Option<usize> {
        // SAFETY: The registry owns the terminated parameter vector.
        Some(unsafe { terminated(self.params()?) }.count())
    }
}

#[repr(C)]
struct Context {
    native: *mut c_void,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: Name,
    namespace: Name,
    visit_free:
        unsafe extern "C" fn(*const TypeRegistry, Name, Visit, *mut c_void),
    debug_candidate: Option<
        unsafe extern "C" fn(*mut c_void, Function, Name, Name, bool, bool),
    >,
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> Function;
    fn cbm_rust_c_adl_namespace(arena: *mut Arena, qualified: Name) -> Name;
}

unsafe fn type_qn(ctx: &Context, ty: Type) -> Name {
    // SAFETY: C lends its resolver and a live operand or signature type.
    unsafe { type_name(c_simplify_type(ctx.native, ty, false)) }
}

unsafe fn has_scope(qualified: Name, scope: Name) -> bool {
    // SAFETY: The compared strings are terminated and remain live through the lookup.
    unsafe {
        if scope.is_null() || *scope == 0 {
            return false;
        }
        let dot = libc::strrchr(qualified, b'.'.into());
        let size = if dot.is_null() {
            0
        } else {
            dot.offset_from(qualified) as usize
        };
        size == libc::strlen(scope) && libc::strncmp(qualified, scope, size) == 0
    }
}

unsafe fn signature_matches(
    ctx: &Context,
    entry: &FunctionRow,
    operands: &[Type],
) -> bool {
    // SAFETY: Both slices borrow live types, and a matching arity establishes
    // the full range of readable parameters.
    unsafe {
        if entry.arity() != Some(operands.len()) {
            return false;
        }
        let params = entry.params().unwrap_or(null());
        operands.iter().enumerate().all(|(i, &operand)| {
            let expected = type_qn(ctx, *params.add(i));
            let actual = type_qn(ctx, operand);
            !expected.is_null()
                && !actual.is_null()
                && libc::strcmp(expected, actual) == 0
        })
    }
}

struct FreeLookup<'a> {
    ctx: &'a Context,
    operator: Name,
    operands: &'a [Type],
    operand_qns: [Name; 2],
    operand_namespaces: [Name; 2],
    matched: Function,
}

unsafe extern "C" fn visit_candidate(state: *mut c_void, row: Function) -> bool {
    // SAFETY: The native iterator lends each live row to this synchronous callback.
    unsafe {
        let search = &mut *state.cast::<FreeLookup<'_>>();
        let ctx = search.ctx;
        let candidate = &*row.cast::<FunctionRow>();
        if !candidate.receiver.is_null()
            || candidate.short.is_null()
            || libc::strcmp(candidate.short, search.operator) != 0
            || candidate.qualified.is_null()
        {
            return true;
        }
        let associated = has_scope(candidate.qualified, ctx.namespace)
            || has_scope(candidate.qualified, ctx.module)
            || has_scope(candidate.qualified, search.operand_namespaces[0])
            || has_scope(candidate.qualified, search.operand_namespaces[1]);
        let binary = search.operands.len() == 2;
        let signature = (binary || associated)
            && signature_matches(ctx, candidate, search.operands);
        if binary && let Some(debug) = ctx.debug_candidate {
            debug(
                ctx.native,
                row,
                search.operand_qns[0],
                search.operand_qns[1],
                associated,
                signature,
            );
        }
        if associated && signature {
            if let Some(previous) = search.matched.cast::<FunctionRow>().as_ref()
                && libc::strcmp(previous.qualified, candidate.qualified) != 0
            {
                search.matched = null();
                return false;
            }
            search.matched = row;
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_lookup_free_operator(
    ctx: &Context,
    operator: Name,
    left: Type,
    right: Type,
    unary: bool,
) -> Function {
    if ctx.registry.is_null()
        || operator.is_null()
        || left.is_null()
        || (!unary && right.is_null())
    {
        return null();
    }
    let operands = [left, right];
    let operands = &operands[..if unary { 1 } else { 2 }];
    let mut search = FreeLookup {
        ctx,
        operator,
        operands,
        operand_qns: [null(); 2],
        operand_namespaces: [null(); 2],
        matched: null(),
    };
    // SAFETY: C lends the context and types and visits rows synchronously.
    unsafe {
        for (i, &operand) in operands.iter().enumerate() {
            search.operand_qns[i] = type_qn(ctx, operand);
        }
        for i in 0..operands.len() {
            search.operand_namespaces[i] =
                cbm_rust_c_adl_namespace(ctx.arena, search.operand_qns[i]);
        }
        (ctx.visit_free)(
            ctx.registry,
            operator,
            visit_candidate,
            ptr::from_mut(&mut search).cast(),
        );
    }
    search.matched
}

fn has_arity(row: Function, arity: c_int) -> bool {
    // SAFETY: Each candidate is either NULL or a live registry function.
    unsafe {
        row.cast::<FunctionRow>().as_ref().is_some_and(|candidate| {
            candidate.arity().map_or(-1, |count| count as c_int) == arity
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_lookup_member_operator(
    ctx: &Context,
    receiver: Name,
    operator: Name,
    arity: c_int,
) -> Function {
    if ctx.registry.is_null() || receiver.is_null() || operator.is_null() {
        return null();
    }
    // SAFETY: The context lends a live registry and terminated names. The
    // registry borrows formatted keys only for the immediate lookup.
    unsafe {
        let direct = cbm_registry_lookup_method_by_args(
            ctx.registry,
            receiver,
            operator,
            arity,
        );
        if has_arity(direct, arity) {
            return direct;
        }
        if !ctx.module.is_null() {
            let qualified = cbm_arena_sprintf(
                ctx.arena,
                c_str(c"%s.%s"),
                ctx.module,
                receiver,
            );
            let found = cbm_registry_lookup_method_by_args(
                ctx.registry,
                qualified,
                operator,
                arity,
            );
            if has_arity(found, arity) {
                return found;
            }
        }
        let found = c_lookup_member(ctx.native, receiver, operator);
        if has_arity(found, arity) {
            found
        } else {
            null()
        }
    }
}
