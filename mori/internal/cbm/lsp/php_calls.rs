//! Resolve PHP function, member, and static calls using the LSP registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    RegisteredFunc, cbm_arena_sprintf, cbm_registry_lookup_func,
};
use crate::php_call_rows::emit_call;
use crate::php_expr::eval_receiver;
use crate::php_names::{ScopeView, cbm_php_scope_view, php_resolve_class_name};
use crate::php_resolver::native::{
    PhpContext, cbm_php_external_qn, cbm_php_node_text, php_lookup_method,
};
use crate::php_use_table::{FUNCTION, cbm_php_find_use};

pub(crate) const INVOCATION: c_int = 0;
pub(crate) const REFERENCE: c_int = 1;

#[repr(C)]
struct FunctionView {
    qn: *const c_char,
    receiver: *const c_char,
    name: *const c_char,
}

unsafe extern "C" {
    fn cbm_php_call_function_view(row: *const RegisteredFunc) -> FunctionView;
    fn cbm_php_visit_short_functions(
        ctx: *const PhpContext,
        name: *const c_char,
        visit: extern "C" fn(*mut c_void, *const RegisteredFunc) -> bool,
        data: *mut c_void,
    );
    fn cbm_php_dynamic_member_reference(
        ctx: *mut PhpContext,
        node: &RawNode,
    ) -> bool;
}

/// # Safety
/// Non-null pointers borrow live NUL-terminated strings.
unsafe fn text<'a>(value: *const c_char) -> Option<&'a CStr> {
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) })
}

struct BestFunction<'a> {
    name: &'a CStr,
    module: &'a [u8],
    row: *const RegisteredFunc,
    score: Option<usize>,
}

extern "C" fn choose_function(
    data: *mut c_void,
    row: *const RegisteredFunc,
) -> bool {
    // SAFETY: The native iterator calls this synchronously with a live row and search.
    let search = unsafe { &mut *data.cast::<BestFunction<'_>>() };
    let function = unsafe { cbm_php_call_function_view(row) };
    if !function.receiver.is_null()
        || unsafe { text(function.name) } != Some(search.name)
    {
        return true;
    }
    let qn = unsafe { text(function.qn) }.unwrap_or(c"").to_bytes();
    let score = search
        .module
        .iter()
        .zip(qn)
        .take_while(|(left, right)| left == right)
        .filter(|(byte, _)| **byte == b'.')
        .count();
    if search.score.is_none_or(|previous| score > previous) {
        search.score = Some(score);
        search.row = row;
    }
    true
}

/// # Safety
/// The PHP context, registry, and query name remain live during the native iteration.
pub(super) unsafe fn first_short_function(
    ctx: *const PhpContext,
    name: *const c_char,
) -> *const RegisteredFunc {
    struct Search {
        name: *const c_char,
        row: *const RegisteredFunc,
    }

    extern "C" fn first(data: *mut c_void, row: *const RegisteredFunc) -> bool {
        // SAFETY: C borrows the search and row only for this synchronous callback.
        unsafe {
            let search = &mut *data.cast::<Search>();
            let function = cbm_php_call_function_view(row);
            if function.receiver.is_null()
                && !function.name.is_null()
                && text(function.name) == text(search.name)
            {
                search.row = row;
                return false;
            }
        }
        true
    }

    let mut search = Search {
        name,
        row: ptr::null(),
    };
    // SAFETY: C borrows a live search record for the duration of the iterator.
    unsafe {
        cbm_php_visit_short_functions(
            ctx,
            name,
            first,
            std::ptr::from_mut(&mut search).cast(),
        )
    };
    search.row
}

struct Pass {
    ctx: *mut PhpContext,
    view: ScopeView,
    kind: c_int,
}

impl Pass {
    fn emit(
        &self,
        qn: *const c_char,
        strategy: &CStr,
        confidence: f32,
        reason: *const c_char,
    ) {
        unsafe {
            emit_call(
                self.ctx,
                qn,
                strategy.as_ptr(),
                confidence,
                reason,
                self.kind,
            )
        };
    }

    fn method(
        &self,
        class: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc {
        unsafe { php_lookup_method(&*self.ctx, class, name) }
    }

    fn external(&self, class: *const c_char) -> bool {
        unsafe { cbm_php_external_qn(&*self.ctx, class) }
    }

    fn missing_method(
        &self,
        class: *const c_char,
        method: *const c_char,
        strategy: &CStr,
    ) {
        // Carry the known receiver through the pipeline join so a same-named
        // project method cannot stand in for this missing method.
        let qn = unsafe {
            cbm_arena_sprintf(self.view.arena, c"%s.%s".as_ptr(), class, method)
        };
        let (strategy, confidence) = if self.external(class) {
            (c"php_external_receiver", 0.95)
        } else {
            (strategy, 0.55)
        };
        self.emit(qn, strategy, confidence, ptr::null());
    }

    fn function(&self, call: Node<'_>) {
        let Some(function) = call.field(c"function") else {
            return;
        };
        let name = unsafe { cbm_php_node_text(self.ctx, function.as_raw()) };
        let Some(name_text) = (unsafe { text(name) }) else {
            return;
        };
        if self.kind == REFERENCE && function.kind() == c"variable_name" {
            let receiver = unsafe { eval_receiver(self.ctx, function.as_raw()) };
            if !receiver.is_null() {
                let method = self.method(receiver, c"__invoke".as_ptr());
                if !method.is_null() {
                    let qn = unsafe { cbm_php_call_function_view(method) }.qn;
                    self.emit(qn, c"php_invokable_reference", 0.95, name);
                }
            }
            return;
        }

        let alias = unsafe { cbm_php_find_use(self.ctx, name, FUNCTION) };
        if !alias.is_null() {
            let function =
                unsafe { cbm_registry_lookup_func(self.view.registry, alias) };
            if !function.is_null() {
                let qn = unsafe { cbm_php_call_function_view(function) }.qn;
                self.emit(qn, c"php_function_namespaced", 0.95, ptr::null());
                return;
            }
        }
        if !self.view.namespace.is_null() && unsafe { *self.view.namespace } != 0
        {
            let qn = unsafe {
                cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    self.view.namespace,
                    name,
                )
            };
            let function =
                unsafe { cbm_registry_lookup_func(self.view.registry, qn) };
            if !function.is_null() {
                let qn = unsafe { cbm_php_call_function_view(function) }.qn;
                self.emit(qn, c"php_function_namespaced", 0.95, ptr::null());
                return;
            }
        }

        let mut best = BestFunction {
            name: name_text,
            module: unsafe { text(self.view.module) }.unwrap_or(c"").to_bytes(),
            row: ptr::null(),
            score: None,
        };
        unsafe {
            cbm_php_visit_short_functions(
                self.ctx,
                name,
                choose_function,
                ptr::from_mut(&mut best).cast(),
            );
        }
        if !best.row.is_null() {
            let qn = unsafe { cbm_php_call_function_view(best.row) }.qn;
            self.emit(qn, c"php_function_global_fallback", 0.70, ptr::null());
        }
    }

    fn method_name(&self, call: Node<'_>) -> Option<*const c_char> {
        let node = call.field(c"name")?;
        if self.kind == REFERENCE
            && unsafe {
                cbm_php_dynamic_member_reference(self.ctx, call.as_raw())
            }
        {
            return None;
        }
        let name = unsafe { cbm_php_node_text(self.ctx, node.as_raw()) };
        (!name.is_null()).then_some(name)
    }

    fn member(&self, call: Node<'_>) {
        let Some(name) = self.method_name(call) else {
            return;
        };
        let Some(obj) = call.field(c"object") else {
            return;
        };
        let class = unsafe { eval_receiver(self.ctx, obj.as_raw()) };
        let Some(class_text) = (unsafe { text(class) }) else {
            return;
        };
        let method = self.method(class, name);
        if !method.is_null() {
            let method = unsafe { cbm_php_call_function_view(method) };
            let strategy = if self.external(class) {
                c"php_external_receiver"
            } else if unsafe { text(method.receiver) } == Some(class_text) {
                c"php_method_typed"
            } else {
                c"php_method_inherited"
            };
            self.emit(method.qn, strategy, 0.95, ptr::null());
        } else if !self.method(class, c"__call".as_ptr()).is_null() {
            let qn = unsafe {
                cbm_arena_sprintf(self.view.arena, c"%s.__call".as_ptr(), class)
            };
            self.emit(qn, c"php_method_dynamic", 0.85, name);
        } else {
            self.missing_method(class, name, c"php_method_typed_unindexed");
        }
    }

    fn static_call(&self, call: Node<'_>) {
        let Some(name) = self.method_name(call) else {
            return;
        };
        let Some(scope) = call.field(c"scope") else {
            return;
        };
        let scope = unsafe { cbm_php_node_text(self.ctx, scope.as_raw()) };
        let Some(scope_text) = (unsafe { text(scope) }) else {
            return;
        };
        let (class, strategy) = match scope_text.to_bytes() {
            b"self" | b"static" => {
                (self.view.enclosing_class, c"php_self_static")
            }
            b"parent" => (self.view.parent_class, c"php_self_static"),
            _ => {
                let class = unsafe { php_resolve_class_name(self.ctx, scope) };
                let strategy = if self.external(class) {
                    c"php_external_receiver"
                } else {
                    c"php_static_resolved"
                };
                (class, strategy)
            }
        };
        if class.is_null() {
            return;
        }
        let method = self.method(class, name);
        if !method.is_null() {
            let qn = unsafe { cbm_php_call_function_view(method) }.qn;
            self.emit(qn, strategy, 0.95, ptr::null());
            return;
        }
        let magic = self.method(class, c"__callStatic".as_ptr());
        if magic.is_null() {
            self.missing_method(class, name, c"php_static_unindexed");
        } else if self.kind == REFERENCE {
            let qn = unsafe { cbm_php_call_function_view(magic) }.qn;
            self.emit(qn, c"php_static_magic_reference", 0.95, name);
        } else {
            let qn = unsafe {
                cbm_arena_sprintf(
                    self.view.arena,
                    c"%s.%s".as_ptr(),
                    class,
                    name,
                )
            };
            self.emit(qn, c"php_dynamic_unresolved", 0.10, ptr::null());
        }
    }
}

/// # Safety
/// The live LSP context and parsed call node belong to the same source.
pub(crate) unsafe fn resolve_call(
    ctx: *mut PhpContext,
    call: &RawNode,
    kind: c_int,
) {
    if call.is_null() {
        return;
    }
    let call = unsafe { Node::from_root(call) };
    let view = unsafe { cbm_php_scope_view(ctx) };
    let pass = Pass { ctx, view, kind };
    match call.kind().to_bytes() {
        b"function_call_expression" => pass.function(call),
        b"member_call_expression" | b"nullsafe_member_call_expression" => {
            pass.member(call)
        }
        b"scoped_call_expression" => pass.static_call(call),
        _ => {}
    }
}
