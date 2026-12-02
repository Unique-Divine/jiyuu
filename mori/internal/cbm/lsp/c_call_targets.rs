//! Native C-family call target selection at explicit call expressions.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null};

use crate::c_member_lookup::{FunctionRow, type_name};
use crate::c_value_expr::Context as Ast;
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    TYPE_FUNC, TYPE_NAMED, TYPE_PARAM, TYPE_TEMPLATE, Type,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::{Scope, cbm_scope_lookup};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, cbm_arena_alloc, cbm_arena_sprintf, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_method,
};

type Name = *const c_char;
type Function = *const RegisteredFunc;
type Node<'a> = BorrowedNode<'a>;
type ReadName = unsafe extern "C" fn(*mut c_void, Name) -> Name;
type Lookup = unsafe extern "C" fn(*mut c_void, Name, Name) -> Function;

#[repr(C)]
struct Context {
    ast: Ast,
    scope: *const Scope,
    class: Name,
    function: Name,
    in_template: bool,
    pending_count: *const c_int,
    build_qn: ReadName,
    resolve_name: ReadName,
    resolve_type: unsafe extern "C" fn(*mut c_void, Name) -> Type,
    concrete_type: unsafe extern "C" fn(*mut c_void, Name) -> bool,
    pointer_target: ReadName,
    scope_class: ReadName,
    scope_method: Lookup,
    base_declares: unsafe extern "C" fn(*mut c_void, Name, Name) -> bool,
    method_by_types: unsafe extern "C" fn(
        *mut c_void,
        Name,
        Name,
        *const Type,
        c_int,
    ) -> Function,
    arguments: unsafe extern "C" fn(
        *mut c_void,
        *const RawNode,
        *mut c_int,
    ) -> *const Type,
    add_pending: unsafe extern "C" fn(*mut c_void, Name, Name, Name, c_int),
    replay_pending:
        unsafe extern "C" fn(*mut c_void, Function, *const Type, c_int),
    adl: unsafe extern "C" fn(*mut c_void, Name, *const RawNode) -> Name,
    emit:
        unsafe extern "C" fn(*mut c_void, Name, Name, Name, f32, *const RawNode),
    unresolved: unsafe extern "C" fn(*mut c_void, Name, Name),
    debug_lookup: Option<unsafe extern "C" fn(Name, Name, c_int)>,
    debug_result: Option<unsafe extern "C" fn(Function)>,
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
    fn c_lookup_member(
        ctx: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> Function;
    fn cbm_rust_c_is_builtin_func(name: Name) -> bool;
    fn cbm_rust_c_is_smart_ptr(name: Name) -> bool;
}

fn qualified(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"qualified_identifier" | b"scoped_identifier"
    )
}

unsafe fn row_function(row: Function) -> Name {
    // SAFETY: The registry lends the live row for the immediate lookup.
    unsafe {
        row.cast::<FunctionRow>()
            .as_ref()
            .map_or(null(), |row| row.qualified)
    }
}

impl Context {
    unsafe fn join(&self, prefix: Name, name: Name) -> Name {
        // SAFETY: C lends terminated names and owns the formatted key.
        unsafe {
            cbm_arena_sprintf(self.ast.arena, c_str(c"%s.%s"), prefix, name)
        }
    }

    unsafe fn lookup(&self, name: Name) -> Function {
        // SAFETY: The registry borrows the lookup key and owns any row found.
        unsafe { cbm_registry_lookup_func(self.ast.registry, name) }
    }

    unsafe fn emit(
        &self,
        site: Node<'_>,
        target: Name,
        source: Name,
        strategy: &CStr,
        confidence: f32,
    ) {
        // SAFETY: The emitter borrows a marked site and terminated strings.
        unsafe {
            written(site.as_raw(), 1);
            (self.emit)(
                self.ast.native,
                target,
                source,
                c_str(strategy),
                confidence,
                site.as_raw(),
            );
        }
    }

    unsafe fn miss(&self, name: Name, reason: &CStr) {
        // SAFETY: Native output owns the row and borrows these terminated strings.
        unsafe { (self.unresolved)(self.ast.native, name, c_str(reason)) }
    }

    unsafe fn arguments(&self, call: Node<'_>) -> (*const Type, c_int) {
        // SAFETY: The callback borrows the call and writes the argument count.
        unsafe {
            let mut count = 0;
            written(call.as_raw(), 1);
            written(&count, 1);
            let args =
                (self.arguments)(self.ast.native, call.as_raw(), &mut count);
            (args, count)
        }
    }

    unsafe fn replay(&self, call: Node<'_>, function: Function) {
        // SAFETY: The row and pending count stay live while replaying this call.
        unsafe {
            if let Some(row) = function.cast::<FunctionRow>().as_ref()
                && !row.type_params.is_null()
            {
                let (args, count) = self.arguments(call);
                if !args.is_null() {
                    (self.replay_pending)(
                        self.ast.native,
                        function,
                        args,
                        count,
                    );
                }
            }
        }
    }

    unsafe fn member(&self, call: Node<'_>, field: Node<'_>) {
        // SAFETY: The AST, registry, and type arena are borrowed from C.
        unsafe {
            let (Some(arg), Some(name)) =
                (field.field(c"argument"), field.field(c"field"))
            else {
                return;
            };
            let name = self.ast.text(name);
            if name.is_null() {
                return;
            }
            let object = self.ast.eval(Some(arg));
            let arrow = field
                .indexed_children()
                .filter(|child| !child.is_named())
                .any(|child| {
                    let text = self.ast.text(child);
                    !text.is_null() && libc::strcmp(text, c_str(c"->")) == 0
                });
            let base = c_simplify_type(self.ast.native, object, arrow);
            let receiver = type_name(base);
            if !receiver.is_null() {
                let (args, count) = self.arguments(call);
                if let Some(debug) = self.debug_lookup {
                    debug(receiver, name, count);
                }
                let mut method = (self.method_by_types)(
                    self.ast.native,
                    receiver,
                    name,
                    args,
                    count,
                );
                if method.is_null() {
                    method = c_lookup_member(self.ast.native, receiver, name);
                }
                if let Some(debug) = self.debug_result {
                    debug(method);
                }
                if let Some(row) = method.cast::<FunctionRow>().as_ref() {
                    let mut strategy = c"lsp_type_dispatch";
                    if !row.receiver.is_null()
                        && libc::strcmp(row.receiver, receiver) != 0
                    {
                        let overridden = cbm_registry_lookup_method(
                            self.ast.registry,
                            receiver,
                            name,
                        );
                        if overridden.is_null() {
                            strategy = c"lsp_base_dispatch";
                        } else {
                            method = overridden;
                            strategy = c"lsp_virtual_dispatch";
                        }
                    } else if (self.base_declares)(
                        self.ast.native,
                        receiver,
                        name,
                    ) {
                        strategy = c"lsp_virtual_dispatch";
                    }
                    if arrow
                        && (*object).kind == TYPE_TEMPLATE
                        && cbm_rust_c_is_smart_ptr((*object).data.template.name)
                    {
                        strategy = c"lsp_smart_ptr_dispatch";
                    }
                    self.emit(
                        call,
                        row_function(method),
                        null(),
                        strategy,
                        0.95,
                    );
                    return;
                }
            }
            if !base.is_null()
                && (*base).kind == TYPE_PARAM
                && !self.function.is_null()
                && self.in_template
            {
                let (_, count) = self.arguments(call);
                (self.add_pending)(
                    self.ast.native,
                    self.function,
                    (*base).data.name,
                    name,
                    count,
                );
            }
            if cbm_type_is_unknown(object) {
                let text = self.ast.text(arg);
                let text = if text.is_null() { c_str(c"?") } else { text };
                self.miss(self.join(text, name), c"unknown_receiver_type");
            } else if !receiver.is_null() {
                self.miss(self.join(receiver, name), c"method_not_found");
            }
        }
    }

    unsafe fn strip_template(&self, name: Name) -> Name {
        // SAFETY: All sliced portions are within the original terminated name.
        unsafe {
            let angle = libc::strchr(name, b'<'.into());
            if angle.is_null() {
                return name;
            }
            let prefix = angle.offset_from(name) as usize;
            let dot = libc::strchr(angle, b'.'.into());
            if dot.is_null() {
                return cbm_arena_strndup(self.ast.arena, name, prefix);
            }
            let close = libc::strchr(angle, b'>'.into());
            if close.is_null() || close >= dot {
                return name;
            }
            let tail = libc::strlen(dot) + 1;
            let out =
                cbm_arena_alloc(self.ast.arena, prefix + tail).cast::<c_char>();
            if out.is_null() {
                return out;
            }
            ptr::copy_nonoverlapping(name, out, prefix);
            ptr::copy_nonoverlapping(dot, out.add(prefix), tail);
            written(out, prefix + tail);
            out
        }
    }

    unsafe fn scoped(&self, call: Node<'_>, callee: Node<'_>) {
        // SAFETY: Native callbacks lend and borrow terminated arena strings.
        unsafe {
            let text = self.ast.text(callee);
            if text.is_null() {
                return;
            }
            let original = (self.build_qn)(self.ast.native, text);
            if original.is_null() {
                return;
            }
            let name = self.strip_template(original);
            if name.is_null() {
                return;
            }
            let (args, count) = self.arguments(call);
            let mut target = if self.ast.module.is_null() {
                null()
            } else {
                self.lookup(self.join(self.ast.module, name))
            };
            if target.is_null() {
                target = self.lookup(name);
            }
            if !target.is_null() {
                self.emit(
                    call,
                    row_function(target),
                    null(),
                    c"lsp_scoped",
                    0.95,
                );
                return;
            }
            let dot = libc::strrchr(name, b'.'.into());
            if !dot.is_null() {
                let member = dot.add(1);
                let prefix_len = dot.offset_from(name) as usize;
                let class = cbm_arena_strndup(self.ast.arena, name, prefix_len);
                let mut method = (self.method_by_types)(
                    self.ast.native,
                    class,
                    member,
                    args,
                    count,
                );
                if method.is_null() && !self.ast.module.is_null() {
                    let class = self.join(self.ast.module, class);
                    method = (self.method_by_types)(
                        self.ast.native,
                        class,
                        member,
                        args,
                        count,
                    );
                }
                if !method.is_null() {
                    self.emit(
                        call,
                        row_function(method),
                        null(),
                        c"lsp_scoped",
                        0.95,
                    );
                    return;
                }
                if !self.ast.module.is_null() {
                    let mut target = self.lookup(member);
                    if target.is_null() {
                        target = self.lookup(self.join(self.ast.module, member));
                    }
                    if !target.is_null() {
                        self.emit(
                            call,
                            row_function(target),
                            null(),
                            c"lsp_scoped",
                            0.90,
                        );
                        return;
                    }
                }
                let class = cbm_arena_strndup(self.ast.arena, name, prefix_len);
                let class = (self.scope_class)(self.ast.native, class);
                if !class.is_null() {
                    let mut method = (self.method_by_types)(
                        self.ast.native,
                        class,
                        member,
                        args,
                        count,
                    );
                    if method.is_null() {
                        method =
                            (self.scope_method)(self.ast.native, class, member);
                    }
                    if !method.is_null() {
                        self.emit(
                            call,
                            row_function(method),
                            null(),
                            c"lsp_scoped",
                            0.95,
                        );
                        return;
                    }
                }
            }
            self.miss(name, c"scoped_not_in_registry");
        }
    }

    unsafe fn template_target(&self, name: Name) -> Function {
        // SAFETY: Qualified names and registry rows remain live for lookup.
        unsafe {
            let name = (self.build_qn)(self.ast.native, name);
            if name.is_null() {
                return null();
            }
            let mut target = self.lookup(name);
            if target.is_null() && !self.ast.module.is_null() {
                target = self.lookup(self.join(self.ast.module, name));
            }
            if !target.is_null() {
                return target;
            }
            let dot = libc::strrchr(name, b'.'.into());
            if dot.is_null() {
                return null();
            }
            let class = cbm_arena_strndup(
                self.ast.arena,
                name,
                dot.offset_from(name) as usize,
            );
            let member = dot.add(1);
            let method =
                cbm_registry_lookup_method(self.ast.registry, class, member);
            if method.is_null() && !self.ast.module.is_null() {
                cbm_registry_lookup_method(
                    self.ast.registry,
                    self.join(self.ast.module, class),
                    member,
                )
            } else {
                method
            }
        }
    }

    unsafe fn template(&self, call: Node<'_>, callee: Node<'_>) {
        // SAFETY: The AST, scoped names, and registry are borrowed from C.
        unsafe {
            let Some(node) = callee.field(c"name") else {
                return;
            };
            let name = self.ast.text(node);
            if name.is_null() {
                return;
            }
            let func = if qualified(node) {
                self.template_target(name)
            } else {
                let qualified = (self.resolve_name)(self.ast.native, name);
                if qualified.is_null() {
                    null()
                } else {
                    self.lookup(qualified)
                }
            };
            if func.is_null() {
                self.miss(
                    (self.build_qn)(self.ast.native, name),
                    c"template_not_in_registry",
                );
            } else {
                self.emit(
                    call,
                    row_function(func),
                    null(),
                    c"lsp_template",
                    0.95,
                );
                if self.pending_count.read() > 0 {
                    self.replay(call, func);
                }
            }
        }
    }

    unsafe fn identifier(&self, call: Node<'_>, callee: Node<'_>) {
        // SAFETY: C lends live lexical and registry rows for this call.
        unsafe {
            let name = self.ast.text(callee);
            if name.is_null() || cbm_rust_c_is_builtin_func(name) {
                return;
            }
            let pointer = (self.pointer_target)(self.ast.native, name);
            if !pointer.is_null() {
                if libc::strncmp(pointer, c_str(c"external."), 9) == 0 {
                    self.emit(call, pointer, name, c"lsp_dll_resolve", 0.80);
                } else {
                    self.emit(call, pointer, name, c"lsp_func_ptr", 0.85);
                }
                return;
            }
            let value = cbm_scope_lookup(self.scope, name);
            if !cbm_type_is_unknown(value) {
                if (*value).kind == TYPE_FUNC {
                    return;
                }
                let receiver =
                    type_name(c_simplify_type(self.ast.native, value, false));
                if !receiver.is_null() {
                    let method = c_lookup_member(
                        self.ast.native,
                        receiver,
                        c_str(c"operator()"),
                    );
                    if !method.is_null() {
                        self.emit(
                            call,
                            row_function(method),
                            null(),
                            c"lsp_operator",
                            0.90,
                        );
                        return;
                    }
                }
            }
            let ty = (self.resolve_type)(self.ast.native, name);
            if !ty.is_null() && (*ty).kind == TYPE_NAMED {
                let receiver = (*ty).data.name;
                if (self.concrete_type)(self.ast.native, receiver) {
                    self.emit(
                        call,
                        self.join(receiver, name),
                        null(),
                        c"lsp_constructor",
                        0.95,
                    );
                    return;
                }
            }
            let target = (self.resolve_name)(self.ast.native, name);
            if !target.is_null() {
                let mut strategy = c"lsp_direct";
                if !self.class.is_null() {
                    let method = cbm_registry_lookup_method(
                        self.ast.registry,
                        self.class,
                        name,
                    );
                    let method = row_function(method);
                    if !method.is_null() && libc::strcmp(target, method) == 0 {
                        strategy = c"lsp_implicit_this";
                    }
                }
                self.emit(call, target, null(), strategy, 0.95);
                if self.pending_count.read() > 0 {
                    self.replay(call, self.lookup(target));
                }
            } else {
                written(call.as_raw(), 1);
                let adl = (self.adl)(self.ast.native, name, call.as_raw());
                if adl.is_null() {
                    self.miss(name, c"function_not_in_registry");
                } else {
                    self.emit(call, adl, null(), c"lsp_adl", 0.90);
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_resolve_call_target(
    ctx: &Context,
    call: RawNode,
) {
    // SAFETY: The caller lends a live call node and resolver state.
    unsafe {
        let call = BorrowedNode::from_root(&call);
        let Some(callee) = call.field(c"function") else {
            return;
        };
        match callee.kind().to_bytes() {
            b"field_expression" => ctx.member(call, callee),
            b"qualified_identifier" | b"scoped_identifier" => {
                ctx.scoped(call, callee)
            }
            b"template_function" => ctx.template(call, callee),
            b"identifier" => ctx.identifier(call, callee),
            _ => {}
        }
    }
}
