//! Expression type cases for the TypeScript resolver.

use std::ffi::{CStr, c_char, c_int, c_long, c_ulong, c_void};
use std::ptr::null;

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::native_tree::RawNode;
use crate::native_type_registry::Arena as NativeArena;
use crate::node_helpers::cbm_node_text;
use crate::ts_eval_memo::{
    EvalMemo, cbm_rust_ts_memo_get, cbm_rust_ts_memo_put,
};
use crate::ts_relater::{
    FUNC, NAMED, Shape, TEMPLATE, TYPE_PARAM, ViewType, terminated,
};
use crate::ts_type_text::ffi::{
    cbm_type_template, cbm_type_tuple, cbm_type_union, mark_written,
};

const BUILTIN: u32 = 9;
const MAX_OBJECT_FIELDS: usize = 31;
const MAX_INFER_ARGS: usize = 7;

type Arena = *mut c_void;
type Native = *mut c_void;
type Names = *const *const c_char;
type Types = *const Type;

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_type_substitute(
        arena: *mut NativeArena,
        ty: Type,
        params: Names,
        args: Types,
    ) -> Type;
    pub(crate) fn cbm_type_object_lit(
        arena: Arena,
        names: Names,
        types: Types,
        call_signature: Type,
        index_value: Type,
    ) -> Type;
}

#[repr(C)]
struct Operations {
    view: ViewType,
    evaluate: unsafe extern "C" fn(Native, RawNode) -> Type,
    identifier: unsafe extern "C" fn(Native, *const c_char) -> Type,
    member: unsafe extern "C" fn(Native, Type, *const c_char) -> Type,
    new_expression: unsafe extern "C" fn(Native, RawNode) -> Type,
    signature_for_call: unsafe extern "C" fn(Native, RawNode, RawNode) -> Type,
    parse_type_text:
        unsafe extern "C" fn(Arena, *const c_char, *const c_char) -> Type,
    embedded_types: unsafe extern "C" fn(*const c_void, *const c_char) -> Names,
    debug_call: unsafe extern "C" fn(*const c_char, c_int),
    debug_return: unsafe extern "C" fn(c_int, *const c_char),
}

#[repr(C)]
struct Input {
    native: Native,
    arena: Arena,
    source: *const c_char,
    module: *const c_char,
    class: *const c_char,
    registry: *const c_void,
    debug: bool,
}

#[repr(C)]
struct EvalState {
    memo: *mut *mut EvalMemo,
    depth: *mut c_int,
    budget: *mut c_long,
    warned: *mut bool,
    degraded: *mut c_ulong,
}

struct Context<'a> {
    input: &'a Input,
    ops: &'a Operations,
}

fn unknown() -> Type {
    // SAFETY: The native unknown singleton is static.
    unsafe { cbm_type_unknown() }
}

impl Context<'_> {
    fn view(&self, ty: Type) -> Shape {
        // SAFETY: The resolver lends the live native type for this view.
        unsafe { (self.ops.view)(ty) }
    }

    fn text(&self, node: RawNode) -> *mut c_char {
        // SAFETY: The node belongs to the source, and the resolver owns the output arena.
        unsafe { cbm_node_text(self.input.arena, node, self.input.source) }
    }

    fn eval(&self, node: RawNode) -> Type {
        // SAFETY: The resolver lends its context and the node's live tree.
        unsafe { (self.ops.evaluate)(self.input.native, node) }
    }

    fn named(&self, name: *const c_char) -> Type {
        // SAFETY: The constructor copies a live name into the resolver's arena.
        unsafe { cbm_type_named(self.input.arena, name) }
    }

    fn builtin(&self, name: &CStr) -> Type {
        // SAFETY: The constructor copies a live name into the resolver's arena.
        unsafe { cbm_type_builtin(self.input.arena, name.as_ptr()) }
    }

    fn return_type(&self, signature: &Shape) -> Type {
        let result = signature.first_return();
        if result.is_null() {
            return unknown();
        }
        // SAFETY: The signature lends a terminated, arena-owned return list.
        let count = unsafe { terminated(signature.returns) }.count();
        if count == 1 {
            result
        } else {
            // SAFETY: The native constructor copies the counted return types.
            unsafe {
                cbm_type_tuple(
                    self.input.arena,
                    signature.returns,
                    count as c_int,
                )
            }
        }
    }

    fn infer_call_return(
        &self,
        signature: &Shape,
        function: RawNode,
        args: RawNode,
    ) -> Type {
        let mut result = self.return_type(signature);
        let result_shape = self.view(result);
        // SAFETY: The function node borrows a live tree throughout.
        unsafe {
            if result_shape.kind == TYPE_PARAM
                && result_shape.name().is_some_and(|name| name == c"this")
                && function.is(c"member_expression")
                && let Some(object) = function.field(c"object")
            {
                let receiver = self.eval(object);
                if !receiver.is_null() && !cbm_type_is_unknown(receiver) {
                    result = receiver;
                }
            }
        }

        if self.view(result).kind == TYPE_PARAM
            && !signature.children.is_null()
            && !args.is_null()
        {
            let mut names = [null::<c_char>(); MAX_INFER_ARGS + 1];
            let mut types = [null(); MAX_INFER_ARGS + 1];
            let mut count = 0;
            // SAFETY: Both lists borrow the live resolver and tree.
            unsafe {
                for (param, arg) in
                    terminated(signature.children).zip(args.named_children())
                {
                    if count == MAX_INFER_ARGS {
                        break;
                    }
                    let param = self.view(param);
                    if param.kind != TYPE_PARAM {
                        continue;
                    }
                    let arg_type = self.eval(arg);
                    if cbm_type_is_unknown(arg_type) {
                        continue;
                    }
                    names[count] = param.name;
                    types[count] = arg_type;
                    count += 1;
                }
                if count > 0 {
                    mark_written(&names[..=count]);
                    mark_written(&types[..=count]);
                    let sub = cbm_type_substitute(
                        self.input.arena.cast(),
                        result,
                        names.as_ptr(),
                        types.as_ptr(),
                    );
                    if !sub.is_null() && !cbm_type_is_unknown(sub) {
                        result = sub;
                    }
                }
            }
        }
        result
    }

    fn object(&self, node: RawNode) -> Type {
        let mut names = [null::<c_char>(); MAX_OBJECT_FIELDS + 1];
        let mut types = [null(); MAX_OBJECT_FIELDS + 1];
        let mut count = 0;
        // SAFETY: Every property belongs to the same live syntax tree.
        unsafe {
            for child in node.named_children() {
                if count == MAX_OBJECT_FIELDS {
                    break;
                }
                let (name, value) = match child.kind().to_bytes() {
                    b"pair" => {
                        let (Some(key), Some(value)) =
                            (child.field(c"key"), child.field(c"value"))
                        else {
                            continue;
                        };
                        let mut key = self.text(key);
                        if key.is_null() {
                            continue;
                        }
                        let bytes = CStr::from_ptr(key).to_bytes();
                        let quote_end =
                            bytes.len().checked_sub(1).filter(|&last| {
                                last > 0
                                    && matches!(bytes[0], b'"' | b'\'')
                                    && bytes[last] == bytes[0]
                            });
                        if let Some(last) = quote_end {
                            key.add(last).write(0);
                            key = key.add(1);
                        }
                        (key, self.eval(value))
                    }
                    b"shorthand_property_identifier" => {
                        let key = self.text(child);
                        if key.is_null() {
                            continue;
                        }
                        (key, (self.ops.identifier)(self.input.native, key))
                    }
                    _ => continue,
                };
                names[count] = name;
                types[count] = value;
                count += 1;
            }
            mark_written(&names[..=count]);
            mark_written(&types[..=count]);
            cbm_type_object_lit(
                self.input.arena,
                names.as_ptr(),
                types.as_ptr(),
                null(),
                null(),
            )
        }
    }

    fn expression(&self, node: RawNode) -> Type {
        // SAFETY: The caller lends a live non-null expression root and its whole tree.
        unsafe {
            match node.kind().to_bytes() {
                b"identifier" | b"shorthand_property_identifier" => {
                    let name = self.text(node);
                    if name.is_null() {
                        unknown()
                    } else {
                        (self.ops.identifier)(self.input.native, name)
                    }
                }
                b"this" if !self.input.class.is_null() => {
                    self.named(self.input.class)
                }
                b"super" if !self.input.class.is_null() => {
                    let parents = (self.ops.embedded_types)(
                        self.input.registry,
                        self.input.class,
                    );
                    if let Some(parent) = terminated(parents).next() {
                        self.named(parent)
                    } else {
                        unknown()
                    }
                }
                b"parenthesized_expression" | b"non_null_expression" => self
                    .eval(node.named_children().next().unwrap_or(RawNode::NULL)),
                b"as_expression"
                | b"satisfies_expression"
                | b"type_assertion" => {
                    let type_node = node
                        .field(c"type")
                        .or_else(|| node.named_children().skip(1).last());
                    let Some(type_node) = type_node else {
                        return unknown();
                    };
                    (self.ops.parse_type_text)(
                        self.input.arena,
                        self.text(type_node),
                        self.input.module,
                    )
                }
                b"member_expression" | b"subscript_expression" => {
                    let (Some(object), Some(property)) =
                        (node.field(c"object"), node.field(c"property"))
                    else {
                        return unknown();
                    };
                    let receiver = self.eval(object);
                    let name = self.text(property);
                    if name.is_null() {
                        unknown()
                    } else {
                        (self.ops.member)(self.input.native, receiver, name)
                    }
                }
                b"new_expression" => {
                    let ty = (self.ops.new_expression)(self.input.native, node);
                    if ty.is_null() { unknown() } else { ty }
                }
                b"call_expression" => {
                    let Some(function) = node.field(c"function") else {
                        return unknown();
                    };
                    let args = node.field(c"arguments").unwrap_or(RawNode::NULL);
                    let signature_type = (self.ops.signature_for_call)(
                        self.input.native,
                        function,
                        args,
                    );
                    let signature = self.view(signature_type);
                    if self.input.debug {
                        let kind = if signature_type.is_null() {
                            -1
                        } else {
                            signature.kind as c_int
                        };
                        (self.ops.debug_call)(function.kind().as_ptr(), kind);
                    }
                    if signature.kind != FUNC {
                        return unknown();
                    }
                    let returns =
                        self.infer_call_return(&signature, function, args);
                    if self.input.debug {
                        let result = self.view(returns);
                        let kind = if returns.is_null() {
                            -1
                        } else {
                            result.kind as c_int
                        };
                        let name = if result.kind == NAMED {
                            result.name
                        } else {
                            c"<other>".as_ptr()
                        };
                        (self.ops.debug_return)(kind, name);
                    }
                    returns
                }
                b"await_expression" => {
                    let ty = self.eval(
                        node.named_children().next().unwrap_or(RawNode::NULL),
                    );
                    let shape = self.view(ty);
                    if shape.kind == TEMPLATE
                        && shape.name().is_some_and(|name| name == c"Promise")
                        && shape.count >= 1
                        && !shape.children.is_null()
                    {
                        shape.children()[0]
                    } else {
                        ty
                    }
                }
                b"string" | b"template_string" => self.builtin(c"string"),
                b"number" => self.builtin(c"number"),
                b"true" | b"false" => self.builtin(c"boolean"),
                b"null" => self.builtin(c"null"),
                b"undefined" => self.builtin(c"undefined"),
                b"array" => {
                    let mut element = unknown();
                    for child in node.named_children() {
                        element = self.eval(child);
                        if !cbm_type_is_unknown(element) {
                            break;
                        }
                    }
                    let args = [element, null()];
                    mark_written(&args);
                    cbm_type_template(
                        self.input.arena,
                        c"Array".as_ptr(),
                        args.as_ptr(),
                        1,
                    )
                }
                b"object" => self.object(node),
                b"ternary_expression" => {
                    let yes = self.eval(
                        node.field(c"consequence").unwrap_or(RawNode::NULL),
                    );
                    let no = self.eval(
                        node.field(c"alternative").unwrap_or(RawNode::NULL),
                    );
                    if cbm_type_is_unknown(yes) {
                        no
                    } else if cbm_type_is_unknown(no) || yes == no {
                        yes
                    } else {
                        let members = [yes, no, null()];
                        mark_written(&members);
                        cbm_type_union(self.input.arena, members.as_ptr(), 2)
                    }
                }
                b"binary_expression" => {
                    let (Some(left), Some(right)) =
                        (node.field(c"left"), node.field(c"right"))
                    else {
                        return unknown();
                    };
                    let left = self.eval(left);
                    let right = self.eval(right);
                    let string_type = |ty| {
                        let ty = self.view(ty);
                        ty.kind == BUILTIN
                            && ty.name().is_some_and(|name| name == c"string")
                    };
                    self.builtin(if string_type(left) || string_type(right) {
                        c"string"
                    } else {
                        c"number"
                    })
                }
                _ => unknown(),
            }
        }
    }
}

/// # Safety
/// C lends a live resolver, expression tree, source buffer, and callbacks for
/// the entire evaluation. The result borrows the file arena or shared registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_eval_expression(
    input: &Input,
    ops: &Operations,
    node: RawNode,
) -> Type {
    Context { input, ops }.expression(node)
}

/// The resolver lends the input, callbacks, live node, and initialized state
/// slots. Recursive evaluation may update those same slots.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_eval_expression_guarded(
    input: &Input,
    ops: &Operations,
    node: RawNode,
    state: &EvalState,
    max_depth: c_int,
    warn: unsafe extern "C" fn(),
) -> Type {
    if node.is_null() {
        return unknown();
    }
    // SAFETY: The resolver lends live slots. Read each value separately so
    // no mutable reference to a slot spans a recursive callback.
    unsafe {
        let id = node.identity();
        let cached = cbm_rust_ts_memo_get(state.memo.read(), id);
        if !cached.is_null() {
            return cached;
        }
        let depth = state.depth.read();
        if depth > max_depth {
            state.degraded.write(state.degraded.read().wrapping_add(1));
            return unknown();
        }
        let budget = state.budget.read();
        if budget >= 0 {
            let remaining = budget - 16;
            state.budget.write(remaining);
            if remaining < 0 {
                if !state.warned.read() {
                    state.warned.write(true);
                    warn();
                }
                state.degraded.write(state.degraded.read().wrapping_add(1));
                return unknown();
            }
        }
        state.depth.write(depth + 1);
        let degraded = state.degraded.read();
        let result = cbm_rust_ts_eval_expression(input, ops, node);
        state.depth.write(state.depth.read() - 1);
        // A descendant that hit a limit may have produced an incomplete type.
        if !result.is_null() && state.degraded.read() == degraded {
            cbm_rust_ts_memo_put(input.arena.cast(), state.memo, id, result);
        }
        result
    }
}
