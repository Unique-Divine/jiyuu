//! Call and callable-reference dispatch in the TypeScript resolver.

use std::ffi::{CStr, c_char, c_uint, c_void};
use std::ptr::null;

use crate::go_eval::native::Type;
use crate::native_tree::RawNode;
use crate::native_type_registry::cbm_registry_lookup_symbol;
use crate::native_type_registry::{
    RegisteredFunc, RegisteredType, cbm_registry_lookup_type,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_member_lookup::cbm_type_substitute;
use crate::ts_relater::{NAMED, TEMPLATE, ViewType};
use crate::ts_symbols::{
    Context as Symbols, exact_imported_function, exact_same_module_function,
};

type Native = *mut c_void;
type Target = *const RegisteredFunc;

const CALL: c_uint = 0;
const REFERENCE: c_uint = 1;
const UNRESOLVED: c_uint = 2;
const CONFIDENCE: f32 = 0.95;

#[repr(C)]
struct Operations {
    view_type: ViewType,
    evaluate: unsafe extern "C" fn(Native, RawNode) -> Type,
    simplify: unsafe extern "C" fn(Native, Type) -> Type,
    unwrap: unsafe extern "C" fn(Type) -> Type,
    lookup_method: unsafe extern "C" fn(Native, Type, *const c_char) -> Target,
    method_for_call:
        unsafe extern "C" fn(Native, Type, *const c_char, RawNode) -> Target,
    symbol_for_call: unsafe extern "C" fn(
        Native,
        *const c_char,
        *const c_char,
        RawNode,
    ) -> Target,
    namespace_call: unsafe extern "C" fn(
        Native,
        *const c_char,
        *const c_char,
        RawNode,
        *mut bool,
    ) -> Target,
    mark_shadow: unsafe extern "C" fn(Native, *const c_char, RawNode),
    emit: unsafe extern "C" fn(
        Native,
        *const c_char,
        *const c_char,
        f32,
        *const c_char,
        RawNode,
        c_uint,
    ),
}

#[repr(C)]
struct Input {
    native: Native,
    arena: *mut c_void,
    source: *const c_char,
    symbols: *const Symbols,
    has_caller: bool,
    cross_file: bool,
}

struct Context<'a> {
    input: &'a Input,
    symbols: &'a Symbols,
    ops: &'a Operations,
}

fn qualified_name(target: Target) -> *const c_char {
    // SAFETY: A native registered function starts with its qualified-name pointer.
    unsafe {
        target
            .cast::<*const c_char>()
            .as_ref()
            .copied()
            .unwrap_or(null())
    }
}

impl Context<'_> {
    fn text(&self, node: RawNode) -> *const c_char {
        // SAFETY: The caller lends the arena and a source buffer covering this tree.
        unsafe { cbm_node_text(self.input.arena, node, self.input.source) }
    }

    fn resolved(
        &self,
        target: Target,
        strategy: &CStr,
        reason: *const c_char,
        site: RawNode,
        mode: c_uint,
    ) {
        // SAFETY: The emitter borrows the resolver, live target name, and site.
        unsafe {
            (self.ops.emit)(
                self.input.native,
                qualified_name(target),
                strategy.as_ptr(),
                CONFIDENCE,
                reason,
                site,
                mode,
            );
        }
    }

    fn missing(&self, name: *const c_char, reason: &CStr, site: RawNode) {
        // SAFETY: The emitter borrows the resolver, optional name, and live site.
        unsafe {
            (self.ops.emit)(
                self.input.native,
                name,
                null(),
                0.0,
                reason.as_ptr(),
                site,
                UNRESOLVED,
            )
        };
    }

    fn bound_method_reference(&self, node: RawNode) {
        if !self.input.cross_file {
            return;
        }
        // SAFETY: The argument and each child borrow the live syntax tree.
        unsafe {
            let (Some(object), Some(property)) =
                (node.field(c"object"), node.field(c"property"))
            else {
                return;
            };
            if !object.is(c"identifier") || !property.is(c"property_identifier")
            {
                return;
            }
            let object_name = self.text(object);
            let method_name = self.text(property);
            if object_name.is_null()
                || method_name.is_null()
                || !self.symbols.has_binding(object_name)
            {
                return;
            }
            let recv = (self.ops.evaluate)(self.input.native, object);
            if recv.is_null() {
                return;
            }
            let base = (self.ops.simplify)(self.input.native, recv);
            if base.is_null() {
                return;
            }
            let base = (self.ops.unwrap)(base);
            if base.is_null()
                || !matches!((self.ops.view_type)(base).kind, NAMED | TEMPLATE)
            {
                return;
            }
            let target =
                (self.ops.lookup_method)(self.input.native, recv, method_name);
            if !qualified_name(target).is_null() {
                self.resolved(
                    target,
                    c"lsp_ts_bound_method_value_reference",
                    null(),
                    property,
                    REFERENCE,
                );
            }
        }
    }

    fn references(&self, call: RawNode) {
        if !self.input.has_caller {
            return;
        }
        // SAFETY: The call and its arguments borrow one live syntax tree.
        unsafe {
            let Some(args) = call.field(c"arguments") else {
                return;
            };
            for arg in
                (0..args.named_child_count()).filter_map(|i| args.named_child(i))
            {
                if arg.is(c"member_expression") {
                    self.bound_method_reference(arg);
                } else if arg.is(c"identifier") {
                    let name = self.text(arg);
                    if self.symbols.has_binding(name) {
                        (self.ops.mark_shadow)(self.input.native, name, arg);
                        continue;
                    }
                    if !self.input.cross_file {
                        continue;
                    }
                    let local = exact_same_module_function(self.symbols, name);
                    if !local.is_null() {
                        self.resolved(
                            local,
                            c"lsp_ts_same_module_value_reference",
                            null(),
                            arg,
                            REFERENCE,
                        );
                        continue;
                    }
                    let imported = exact_imported_function(self.symbols, name);
                    if !imported.is_null() {
                        if self.symbols.alias(name) != name {
                            self.resolved(
                                imported,
                                c"lsp_callable_value_reference",
                                name,
                                arg,
                                REFERENCE,
                            );
                        } else {
                            self.resolved(
                                imported,
                                c"lsp_ts_import_value_reference",
                                null(),
                                arg,
                                REFERENCE,
                            );
                        }
                    }
                }
            }
        }
    }

    fn method_call(&self, call: RawNode, function: RawNode, args: RawNode) {
        // SAFETY: The caller provides live call, callee, and argument nodes.
        unsafe {
            let (Some(object), Some(property)) =
                (function.field(c"object"), function.field(c"property"))
            else {
                return;
            };
            let method_name = self.text(property);
            if method_name.is_null() {
                return;
            }
            if object.is(c"identifier") {
                let owner = self.text(object);
                if !owner.is_null() && !self.symbols.has_binding(owner) {
                    let mut is_import = false;
                    let target = (self.ops.namespace_call)(
                        self.input.native,
                        owner,
                        method_name,
                        args,
                        &mut is_import,
                    );
                    if !target.is_null() {
                        self.resolved(
                            target,
                            c"lsp_ts_namespace",
                            null(),
                            call,
                            CALL,
                        );
                        return;
                    }
                    if is_import {
                        self.missing(
                            self.symbols.joined(owner, method_name),
                            c"module_symbol_not_in_registry",
                            call,
                        );
                        return;
                    }
                }
            }
            let receiver = (self.ops.evaluate)(self.input.native, object);
            let target = (self.ops.method_for_call)(
                self.input.native,
                receiver,
                method_name,
                args,
            );
            if target.is_null() {
                self.missing(method_name, c"method_not_in_registry", call);
            } else {
                self.resolved(target, c"lsp_ts_method", null(), call, CALL);
            }
        }
    }

    fn identifier_call(&self, call: RawNode, function: RawNode, args: RawNode) {
        let name = self.text(function);
        if name.is_null() || self.symbols.has_binding(name) {
            return;
        }
        // SAFETY: The callee name and all symbol and argument data remain live.
        unsafe {
            let module = self.symbols.module_qn;
            if !module.is_null() {
                let local = (self.ops.symbol_for_call)(
                    self.input.native,
                    module,
                    name,
                    args,
                );
                if !local.is_null() {
                    self.resolved(local, c"lsp_ts_local", null(), call, CALL);
                    return;
                }
            }
            if let Some(module) =
                self.symbols.import_modules(CStr::from_ptr(name)).next()
            {
                let member = self.symbols.alias(name);
                let target = (self.ops.symbol_for_call)(
                    self.input.native,
                    module,
                    member,
                    args,
                );
                if target.is_null() {
                    self.missing(
                        self.symbols.joined(module, member),
                        c"import_symbol_not_in_registry",
                        call,
                    );
                } else if member != name {
                    self.resolved(target, c"lsp_import_alias", name, call, CALL);
                } else {
                    self.resolved(target, c"lsp_ts_import", null(), call, CALL);
                }
                return;
            }
            self.missing(name, c"func_not_in_registry", call);
        }
    }

    fn call(&self, call: RawNode) {
        // SAFETY: The caller lends the call site and its whole syntax tree.
        unsafe {
            let Some(mut function) = call.field(c"function") else {
                return;
            };
            if function.is(c"await_expression") {
                function = function.named_child(0).unwrap_or(function);
            }
            let args = call.field(c"arguments").unwrap_or(RawNode::NULL);
            if function.is(c"member_expression") {
                self.method_call(call, function, args);
            } else if function.is(c"identifier") {
                self.identifier_call(call, function, args);
            }
        }
    }
}

/// # Safety
/// All inputs and callback results borrow the caller's live resolver and tree.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_resolve_call(
    input: &Input,
    ops: &Operations,
    call: RawNode,
    references: bool,
) {
    let ctx = Context {
        input,
        // SAFETY: The caller supplies the same live symbol context for this evaluation.
        symbols: unsafe { &*input.symbols },
        ops,
    };
    if references {
        ctx.references(call);
    } else {
        ctx.call(call);
    }
}

#[repr(C)]
struct MethodSignature {
    ty: Type,
    receiver: *const c_char,
}

#[repr(C)]
struct RegisteredParameters {
    owner: *const c_char,
    names: *const *const c_char,
}

#[repr(C)]
struct SignatureOps {
    method: unsafe extern "C" fn(Target) -> MethodSignature,
    parameters:
        unsafe extern "C" fn(*const RegisteredType) -> RegisteredParameters,
    member_type: unsafe extern "C" fn(Native, Type, *const c_char) -> Type,
}

impl Context<'_> {
    // Only substitute parameters owned by this template. Inherited methods can
    // declare their own parameters.
    unsafe fn method_signature(
        &self,
        receiver: Type,
        method: Target,
        ops: &SignatureOps,
    ) -> Type {
        if method.is_null() {
            return null();
        }
        // SAFETY: The receiver, registry row and callbacks are live in the current resolver.
        unsafe {
            let signature = (ops.method)(method);
            if signature.ty.is_null() {
                return null();
            }
            let base = (self.ops.simplify)(self.input.native, receiver);
            if base.is_null() {
                return signature.ty;
            }
            let base = (self.ops.unwrap)(base);
            let shape = (self.ops.view_type)(base);
            if shape.kind != TEMPLATE || shape.children.is_null() {
                return signature.ty;
            }
            let registered =
                cbm_registry_lookup_type(self.symbols.registry, shape.name);
            if registered.is_null() {
                return signature.ty;
            }
            let parameters = (ops.parameters)(registered);
            if parameters.owner.is_null()
                || parameters.names.is_null()
                || signature.receiver.is_null()
                || CStr::from_ptr(parameters.owner)
                    != CStr::from_ptr(signature.receiver)
            {
                return signature.ty;
            }
            let result = cbm_type_substitute(
                self.input.arena.cast(),
                signature.ty,
                parameters.names,
                shape.children,
            );
            if result.is_null() {
                signature.ty
            } else {
                result
            }
        }
    }

    unsafe fn member_signature(
        &self,
        node: RawNode,
        args: RawNode,
        ops: &SignatureOps,
    ) -> Type {
        // SAFETY: Both operand nodes and the extracted names are live in the resolver.
        unsafe {
            let (Some(object), Some(property)) =
                (node.field(c"object"), node.field(c"property"))
            else {
                return null();
            };
            let name = self.text(property);
            if name.is_null() {
                return null();
            }
            if object.is(c"identifier") {
                let object_name = self.text(object);
                if !self.symbols.has_binding(object_name) {
                    let mut imported = false;
                    let target = (self.ops.namespace_call)(
                        self.input.native,
                        object_name,
                        name,
                        args,
                        &mut imported,
                    );
                    if !target.is_null() {
                        return (ops.method)(target).ty;
                    }
                    if imported {
                        return null();
                    }
                }
            }
            let receiver = (self.ops.evaluate)(self.input.native, object);
            let method = (self.ops.method_for_call)(
                self.input.native,
                receiver,
                name,
                args,
            );
            let signature = self.method_signature(receiver, method, ops);
            if signature.is_null() {
                // A callable field uses its member type. Keep the receiver
                // already evaluated above for fluent chains.
                (ops.member_type)(self.input.native, receiver, name)
            } else {
                signature
            }
        }
    }

    // Both chained return typing and contextual callback typing use the
    // same overload as call resolution.
    unsafe fn signature_for_call(
        &self,
        function: RawNode,
        args: RawNode,
        ops: &SignatureOps,
    ) -> Type {
        if function.is_null() {
            return null();
        }
        // SAFETY: The function node, its exact name and the registry are borrowed from C.
        unsafe {
            if function.is(c"member_expression") {
                return self.member_signature(function, args, ops);
            }
            if function.is(c"identifier") {
                let name = self.text(function);
                if !name.is_null() {
                    let name_text = CStr::from_ptr(name);
                    if self.symbols.has_binding(name) {
                        return self.symbols.identifier(name_text);
                    }
                    let mut target = null();
                    if !self.symbols.module_qn.is_null() {
                        target = (self.ops.symbol_for_call)(
                            self.input.native,
                            self.symbols.module_qn,
                            name,
                            args,
                        );
                    }
                    if target.is_null() {
                        let import = self.symbols.import_module(Some(name_text));
                        if !import.module.is_null() {
                            target = (self.ops.symbol_for_call)(
                                self.input.native,
                                import.module,
                                self.symbols.alias(name),
                                args,
                            );
                        }
                    }
                    if !target.is_null() {
                        return (ops.method)(target).ty;
                    }
                }
            }
            (self.ops.evaluate)(self.input.native, function)
        }
    }
}

/// # Safety
/// C lends the live resolver along with both nodes and callback tables.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_call_signature(
    input: &Input,
    call: &Operations,
    signature: &SignatureOps,
    function: RawNode,
    args: RawNode,
) -> Type {
    // SAFETY: C keeps the borrowed symbol context live through signature selection.
    let Some(symbols) = (unsafe { input.symbols.as_ref() }) else {
        return null();
    };
    // SAFETY: The tree and resolver are live.
    unsafe {
        Context {
            input,
            ops: call,
            symbols,
        }
        .signature_for_call(function, args, signature)
    }
}

/// Can a default import under this local name mean the symbol `value`? It has
/// the name of its file (`kit.Card.Card`) or the local name. An import of an
/// outside package can have a function of the project by chance.
fn is_default_symbol(value: &CStr, local: &CStr) -> bool {
    let mut parts = value.to_bytes().rsplit(|byte| *byte == b'.');
    let Some(name) = parts.next() else {
        return false;
    };
    name == local.to_bytes() || parts.next() == Some(name)
}

impl Context<'_> {
    fn jsx(&self, element: RawNode) {
        if element.is_null() {
            return;
        }
        // SAFETY: C lends the live syntax tree, registry, and resolver arena.
        unsafe {
            let tag = if element.is(c"jsx_element") {
                element.named_child(0).unwrap_or(element)
            } else {
                element
            };
            let Some(name_node) = tag.field(c"name") else {
                return;
            };
            let name = self.text(name_node);
            if name.is_null() {
                return;
            }
            let name_text = CStr::from_ptr(name);
            // Intrinsics have no graph target. A local binding owns the
            // identifier even when a same-named component exists.
            if name_text.is_empty()
                || name_text.to_bytes()[0].is_ascii_lowercase()
                || self.symbols.has_binding(name)
            {
                return;
            }
            if !self.symbols.module_qn.is_null() {
                let local = cbm_registry_lookup_symbol(
                    self.symbols.registry,
                    self.symbols.module_qn,
                    name,
                );
                if !local.is_null() {
                    self.resolved(local, c"lsp_ts_jsx", null(), tag, CALL);
                    return;
                }
            }
            if let Some(module) = self.symbols.import_modules(name_text).next() {
                // The cross-file pass resolves relative specifiers to module
                // QNs. A per-file edge to a raw specifier would hide that edge.
                if CStr::from_ptr(module).to_bytes().starts_with(b".") {
                    self.missing(name, c"jsx_import_unresolved_path", tag);
                    return;
                }
                let member = self.symbols.alias(name);
                let mut target = cbm_registry_lookup_symbol(
                    self.symbols.registry,
                    module,
                    member,
                );
                // A default import can name the function itself.
                let is_value = target.is_null();
                if is_value
                    && is_default_symbol(CStr::from_ptr(module), name_text)
                {
                    target = self.symbols.function(module);
                }
                if !target.is_null() {
                    if member == name && !is_value {
                        self.resolved(
                            target,
                            c"lsp_ts_jsx_import",
                            null(),
                            tag,
                            CALL,
                        );
                    } else {
                        self.resolved(
                            target,
                            c"lsp_import_alias",
                            name,
                            tag,
                            CALL,
                        );
                    }
                    return;
                }
            }
            self.missing(name, c"jsx_component_not_in_registry", tag);
        }
    }
}

/// # Safety
/// C lends the resolver inputs, operations, and live tree through this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_resolve_jsx(
    input: &Input,
    ops: &Operations,
    element: RawNode,
) {
    // SAFETY: C lends the symbol context for this call.
    let Some(symbols) = (unsafe { input.symbols.as_ref() }) else {
        return;
    };
    Context {
        input,
        symbols,
        ops,
    }
    .jsx(element);
}
