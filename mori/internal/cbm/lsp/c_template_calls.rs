//! C-family call arguments and replay of dependent member calls.

use std::ffi::{c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr::null;

use crate::c_member_lookup::{FunctionRow, REFERENCE, RVALUE_REF, type_name};
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{c_str, write, written};
use crate::go_eval::native::{TYPE_FUNC, TYPE_PARAM, TYPE_POINTER, Type};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, cbm_arena_alloc, cbm_arena_sprintf,
};
use crate::ts_relater::terminated;

type Name = *const c_char;
type Eval = unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type;
type Emit = unsafe extern "C" fn(*mut c_void, Name, Name, f32);

#[repr(C)]
struct Parameters {
    ast: Ast,
    names: *mut *const Name,
    defaults: *mut *const Type,
    count: *mut c_int,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_parse_template_parameters(
    ctx: &Parameters,
    node: RawNode,
) {
    // SAFETY: C lends a live declaration node and mutable slots for its template state.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        let Some(parameters) = node.field(c"parameters") else {
            return;
        };
        write(ctx.count, 0);
        let count = parameters.named_child_count() as usize;
        if count == 0 {
            return;
        }
        let names =
            cbm_arena_alloc(ctx.ast.arena, (count + 1) * size_of::<Name>())
                .cast::<Name>();
        let defaults =
            cbm_arena_alloc(ctx.ast.arena, (count + 1) * size_of::<Type>())
                .cast::<Type>();
        if names.is_null() || defaults.is_null() {
            return;
        }
        let mut index = 0;
        for parameter in named(parameters)
            .filter(|parameter| {
                matches!(
                    parameter.kind().to_bytes(),
                    b"type_parameter_declaration"
                        | b"optional_type_parameter_declaration"
                )
            })
            .take(16)
        {
            let name = parameter.field(c"name").or_else(|| {
                named(parameter).find(|child| {
                    matches!(
                        child.kind().to_bytes(),
                        b"type_identifier" | b"identifier"
                    )
                })
            });
            let mut name = name.map_or(null(), |name| ctx.ast.text(name));
            if name.is_null() {
                name = cbm_arena_sprintf(
                    ctx.ast.arena,
                    c_str(c"T%d"),
                    index as c_int,
                );
            }
            names.add(index).write(name);
            let default = parameter
                .field(c"default_type")
                .or_else(|| parameter.field(c"default"));
            defaults
                .add(index)
                .write(default.map_or(null(), |node| ctx.ast.parse(Some(node))));
            index += 1;
        }
        names.add(index).write(null());
        defaults.add(index).write(null());
        written(names, index + 1);
        written(defaults, index + 1);
        write(ctx.names, names.cast_const());
        write(ctx.defaults, defaults.cast_const());
        write(ctx.count, index as c_int);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_template_default(
    names: *const Name,
    defaults: *const Type,
    count: c_int,
    name: Name,
) -> Type {
    if name.is_null() || names.is_null() || defaults.is_null() {
        return null();
    }
    // SAFETY: C lends parallel arrays with at least count live entries.
    unsafe {
        for i in 0..count as isize {
            let parameter = *names.offset(i);
            if !parameter.is_null() && libc::strcmp(parameter, name) == 0 {
                return *defaults.offset(i);
            }
        }
    }
    null()
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> *const RegisteredFunc;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_extract_call_arg_types(
    ctx: *mut c_void,
    arena: *mut Arena,
    evaluate: Eval,
    call: RawNode,
    out_count: *mut c_int,
) -> *const Type {
    // SAFETY: C lends the call tree, resolver, writable count, and arena.
    unsafe {
        write(out_count, 0);
        if call.is_null() {
            return null();
        }
        let call = BorrowedNode::from_root(&call);
        let Some(args) = call.field(c"arguments") else {
            return null();
        };
        let count = args.named_child_count();
        if count == 0 {
            return null();
        }
        let types =
            cbm_arena_alloc(arena, (count as usize + 1) * size_of::<Type>())
                .cast::<Type>();
        if types.is_null() {
            return null();
        }
        let mut filled = 0;
        for arg in (0..count).filter_map(|i| args.named_child(i)) {
            written(arg.as_raw(), 1);
            types.add(filled).write(evaluate(ctx, arg.as_raw()));
            filled += 1;
        }
        types.add(filled).write(null());
        written(types, filled + 1);
        write(out_count, filled as c_int);
        types
    }
}

/// Matches the native rows allocated by c_add_pending_template_call.
#[repr(C)]
struct Pending {
    caller: Name,
    type_param: Name,
    method: Name,
    _arg_count: c_int,
}

#[repr(C)]
struct Replay {
    native: *mut c_void,
    pending: *const Pending,
    pending_count: c_int,
    enclosing_func: *mut Name,
    emit: Emit,
}

unsafe fn formal_parameter(mut formal: Type) -> Name {
    // SAFETY: C lends the formal and its referenced types. Follow the tag
    // before reading the active member of the type union.
    unsafe {
        while let Some(value) = formal.as_ref() {
            match value.kind {
                TYPE_POINTER | REFERENCE | RVALUE_REF => {
                    formal = value.data.element
                }
                TYPE_PARAM => return value.data.name,
                _ => break,
            }
        }
        null()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_resolve_pending_template_calls(
    view: &Replay,
    callee: *const RegisteredFunc,
    args: *const Type,
    arg_count: c_int,
) {
    // SAFETY: C lends live registry, scope, template rows, and call arguments.
    unsafe {
        let Some(callee) = callee.cast::<FunctionRow>().as_ref() else {
            return;
        };
        if callee.type_params.is_null() || args.is_null() {
            return;
        }

        let mut parameters = [null(); 8];
        let mut count = 0;
        for (slot, name) in
            parameters.iter_mut().zip(terminated(callee.type_params))
        {
            *slot = name;
            count += 1;
        }
        let parameters = &parameters[..count];
        let mut inferred = [null(); 8];
        if let Some(signature) = callee.signature.as_ref()
            && signature.kind == TYPE_FUNC
        {
            for (i, formal) in terminated(signature.data.signature.params)
                .take(arg_count.max(0) as usize)
                .enumerate()
            {
                let arg = *args.add(i);
                if arg.is_null() {
                    continue;
                }
                let formal = formal_parameter(formal);
                if formal.is_null() {
                    continue;
                }
                for (j, &parameter) in parameters.iter().enumerate() {
                    if libc::strcmp(parameter, formal) == 0 {
                        inferred[j] = c_simplify_type(view.native, arg, false);
                    }
                }
            }
        }

        let enclosing = view.enclosing_func.read();
        write(view.enclosing_func, callee.qualified);
        for i in 0..view.pending_count as isize {
            let row = &*view.pending.offset(i);
            if row.caller.is_null()
                || row.type_param.is_null()
                || row.method.is_null()
                || libc::strcmp(row.caller, callee.qualified) != 0
            {
                continue;
            }
            for (j, &parameter) in parameters.iter().enumerate() {
                if libc::strcmp(parameter, row.type_param) != 0
                    || inferred[j].is_null()
                {
                    continue;
                }
                let receiver = type_name(inferred[j]);
                if receiver.is_null() {
                    continue;
                }
                let method = c_lookup_member(view.native, receiver, row.method);
                if let Some(method) = method.cast::<FunctionRow>().as_ref() {
                    (view.emit)(
                        view.native,
                        method.qualified,
                        c_str(c"lsp_template_instantiation"),
                        0.90,
                    );
                }
                break;
            }
        }
        write(view.enclosing_func, enclosing);
    }
}
