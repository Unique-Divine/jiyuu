//! Resolve Java invocations and publish their native call records.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::java_access::{STATIC_IMPORT, cbm_type_is_unknown};
use crate::java_expression::{Action, cbm_java_eval_expression_action};
use crate::java_method::{java_lookup_method, method_receiver};
use crate::java_type_name::cbm_java_type_import_row;
use crate::java_type_node::{
    JavaContext, cbm_ffi_mark_written, cbm_java_type_node_text,
    java_resolve_type_name,
};
use crate::native_calls::{CallArray, NativeCall};
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_sprintf,
    cbm_arena_strndup, cbm_registry_lookup_method, cbm_registry_lookup_type,
};
use crate::resolver::SourceSite;

pub(crate) const INVOCATION: u32 = 0;
const CALL_REFERENCE: u32 = 1;
const UNKNOWN_SITE: SourceSite = SourceSite {
    start: 0,
    end: 0,
    origin: 0,
};
const IMPORT_TYPE: c_int = 0;
const IMPORT_ON_DEMAND: c_int = 2;

#[repr(C)]
pub(crate) struct CallSink {
    pub(crate) arena: *mut Arena,
    pub(crate) registry: *const TypeRegistry,
    output: *mut CallArray,
    caller: *const c_char,
}

#[repr(C)]
pub(crate) struct DispatchView {
    pub(crate) sink: CallSink,
    pub(crate) scope: *const c_void,
    pub(crate) class: *const c_char,
    pub(crate) superclass: *const c_char,
    enclosing: *const *const c_char,
    enclosing_depth: c_int,
    import_names: *const *const c_char,
    import_targets: *const *const c_char,
    import_kinds: *const c_int,
    import_count: c_int,
    module: *const c_char,
    package: *const c_char,
    registry_count: c_int,
    fallback: *const TypeRegistry,
    memo_names: *mut *const c_char,
    memo_values: *mut bool,
    memo_count: c_int,
    memo_next: *mut c_int,
    max_inherit_hops: c_int,
}

#[repr(C)]
struct DispatchType {
    name: *const c_char,
    methods: *const *const c_char,
    embedded: *const *const c_char,
    is_interface: bool,
    is_alias: bool,
    _is_project: bool,
    namespace: *const c_char,
}

impl DispatchType {
    // File and cross registrations stamp a namespace. JDK rows omit it.
    unsafe fn is_project(&self) -> bool {
        // SAFETY: A present namespace points to a live C string.
        unsafe { !self.namespace.is_null() && *self.namespace != 0 }
    }
}

#[repr(C)]
pub(crate) struct DispatchFunc {
    pub(crate) name: *const c_char,
    receiver: *const c_char,
}

#[repr(C)]
struct PrefixIter {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn cbm_java_dispatch_type(row: *const RegisteredType) -> DispatchType;
    fn cbm_java_dispatch_type_at(
        registry: *const TypeRegistry,
        i: c_int,
    ) -> DispatchType;
    pub(crate) fn cbm_java_dispatch_func(
        row: *const RegisteredFunc,
    ) -> DispatchFunc;
    fn cbm_java_registry_project_prefix_exists(
        base: *const TypeRegistry,
        prefix: *const c_char,
    ) -> bool;
    fn cbm_java_registry_fallback(
        registry: *const TypeRegistry,
    ) -> *const TypeRegistry;
    fn cbm_registry_types_with_qn_prefix(
        registry: *const TypeRegistry,
        prefix: *const c_char,
        direct_only: bool,
        scratch: *mut Arena,
        iter: *mut PrefixIter,
    ) -> bool;
    fn cbm_qn_prefix_iter_next(iter: *mut PrefixIter) -> c_int;
    fn cbm_java_push_call(
        out: *mut CallArray,
        arena: *mut Arena,
        call: &NativeCall,
    );
}

/// # Safety
/// C lends a live registry chain, an optional terminated prefix, and native
/// storage for the scratch arena and iterator.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_registry_project_prefix_exists_rust(
    mut registry: *const TypeRegistry,
    prefix: *const c_char,
    scratch: *mut Arena,
    iter: *mut PrefixIter,
) -> bool {
    // SAFETY: The iterator yields in-range rows of the current registry.
    let mut project = false;
    unsafe {
        while !registry.is_null() && !project {
            if cbm_registry_types_with_qn_prefix(
                registry, prefix, true, scratch, iter,
            ) {
                let mut row = cbm_qn_prefix_iter_next(iter);
                while row >= 0 && !project {
                    project =
                        cbm_java_dispatch_type_at(registry, row).is_project();
                    row = cbm_qn_prefix_iter_next(iter);
                }
            }
            // Each iterator sees only one layer.
            registry = cbm_java_registry_fallback(registry);
        }
    }
    project
}

fn short_name(name: &[u8]) -> &[u8] {
    name.rsplit(|&byte| byte == b'.').next().unwrap_or(name)
}

// The caller keeps the native null-terminated array and its strings live.
unsafe fn names<'a>(
    mut list: *const *const c_char,
) -> impl Iterator<Item = &'a CStr> {
    std::iter::from_fn(move || {
        // SAFETY: Start with a nullable array and stop at its first terminator.
        unsafe {
            if list.is_null() || (*list).is_null() {
                return None;
            }
            let name = CStr::from_ptr(*list);
            list = list.add(1);
            Some(name)
        }
    })
}

impl CallSink {
    pub(crate) fn count(&self) -> c_int {
        if self.output.is_null() {
            -1
        } else {
            // SAFETY: The sink borrows the native array through the walk.
            unsafe { (*self.output).count }
        }
    }

    pub(crate) fn stamp_since(&self, first: c_int, node: BorrowedNode<'_>) {
        let out = self.output;
        if out.is_null() || first < 0 {
            return;
        }
        let range = node.range();
        // SAFETY: The native array lends its initialized rows, and the node
        // and their byte offsets refer to the same source buffer.
        unsafe {
            for i in first..(*out).count {
                let row = (*out).items.add(i as usize);
                (*row).site.start = range.start as u32;
                (*row).site.end = range.end as u32;
            }
        }
    }

    fn callee_is_external(&self, callee: &CStr) -> bool {
        if self.registry.is_null() {
            return false;
        }
        // SAFETY: The native registry and its rows are borrowed for this call.
        unsafe {
            let row = cbm_registry_lookup_type(self.registry, callee.as_ptr());
            if !row.is_null() {
                return !cbm_java_dispatch_type(row).is_project();
            }
            let Some(dot) =
                callee.to_bytes().iter().rposition(|&byte| byte == b'.')
            else {
                return false;
            };
            // The C resolver bounds the owner lookup to JAVA_LSP_BUF.
            let mut owner = [0; 1024];
            if dot == 0 || dot >= owner.len() {
                return false;
            }
            owner[..dot].copy_from_slice(&callee.to_bytes()[..dot]);
            cbm_ffi_mark_written(owner.as_ptr().cast(), dot + 1);
            let row =
                cbm_registry_lookup_type(self.registry, owner.as_ptr().cast());
            !row.is_null() && !cbm_java_dispatch_type(row).is_project()
        }
    }

    fn push(
        &self,
        callee: *const c_char,
        strategy: *const c_char,
        confidence: f32,
        reason: *const c_char,
        kind: u32,
        site: SourceSite,
    ) {
        let row = NativeCall {
            caller: self.caller,
            callee,
            strategy,
            confidence,
            reason,
            kind,
            site,
            signature: null(),
        };
        // SAFETY: The native arena and output array outlive this push.
        // All stored strings are arena-owned, registry-owned, or static.
        unsafe { cbm_java_push_call(self.output, self.arena, &row) };
    }

    pub(crate) fn resolved(
        &self,
        callee: *const c_char,
        strategy: &CStr,
        confidence: f32,
        kind: u32,
    ) {
        if self.output.is_null() || self.caller.is_null() || callee.is_null() {
            return;
        }
        // SAFETY: The callee name is an arena, registry, or static C string.
        let strategy = if kind == INVOCATION
            && self.callee_is_external(unsafe { CStr::from_ptr(callee) })
        {
            c"lsp_external"
        } else {
            strategy
        };
        self.push(
            callee,
            strategy.as_ptr(),
            confidence,
            null(),
            kind,
            UNKNOWN_SITE,
        );
    }

    fn unresolved(&self, spelling: *const c_char, reason: &CStr, kind: u32) {
        if self.output.is_null() || self.caller.is_null() {
            return;
        }
        let callee = if spelling.is_null() {
            c"?".as_ptr()
        } else {
            spelling
        };
        self.push(
            callee,
            c"lsp_unresolved".as_ptr(),
            0.0,
            reason.as_ptr(),
            kind,
            UNKNOWN_SITE,
        );
    }

    pub(crate) fn reference(
        &self,
        callee: *const c_char,
        outcome: Result<&'static CStr, &'static CStr>,
        node: BorrowedNode<'_>,
    ) {
        if self.output.is_null() || self.caller.is_null() {
            return;
        }
        let (callee, strategy, confidence, reason) = match outcome {
            Ok(strategy) if !callee.is_null() => {
                (callee, strategy, 0.90, null())
            }
            Ok(_) => return,
            Err(reason) => {
                let spelling = if callee.is_null() {
                    c"?".as_ptr()
                } else {
                    callee
                };
                (spelling, c"lsp_unresolved", 0.0, reason.as_ptr())
            }
        };
        let range = node.range();
        let site = SourceSite {
            start: range.start as u32,
            end: range.end as u32,
            origin: 0,
        };
        self.push(
            callee,
            strategy.as_ptr(),
            confidence,
            reason,
            CALL_REFERENCE,
            site,
        );
    }

    pub(crate) fn qualified(
        &self,
        owner: *const c_char,
        name: *const c_char,
    ) -> *const c_char {
        // SAFETY: Both names are live C strings and the result is arena-owned.
        unsafe { cbm_arena_sprintf(self.arena, c"%s.%s".as_ptr(), owner, name) }
    }
}

enum Implementers {
    None,
    One(*const c_char),
    Many,
}

struct Dispatch<'a> {
    ctx: *mut JavaContext,
    view: &'a DispatchView,
}

impl Dispatch<'_> {
    fn text(&self, node: BorrowedNode<'_>) -> *const c_char {
        // SAFETY: The node belongs to the native context's live source tree.
        unsafe { cbm_java_type_node_text(self.ctx, node.as_raw()) }
    }

    fn lookup(
        &self,
        owner: *const c_char,
        name: &CStr,
        arity: c_int,
    ) -> *const RegisteredFunc {
        // SAFETY: Names and the context stay live during the native lookup.
        unsafe { java_lookup_method(self.ctx, owner, name.as_ptr(), arity) }
    }

    fn resolve_on(
        &self,
        owner: *const c_char,
        name: &CStr,
        arity: c_int,
    ) -> Option<DispatchFunc> {
        let row = self.lookup(owner, name, arity);
        // SAFETY: A non-null row belongs to the live native registry.
        (!row.is_null()).then(|| unsafe { cbm_java_dispatch_func(row) })
    }

    fn emit_dispatch(&self, method: DispatchFunc, owner: *const c_char) {
        // SAFETY: The receiver and owner are live registry or arena strings.
        let inherited = !method.receiver.is_null()
            && unsafe {
                CStr::from_ptr(method.receiver) != CStr::from_ptr(owner)
            };
        let strategy = if inherited {
            c"lsp_inherited_dispatch"
        } else {
            c"lsp_type_dispatch"
        };
        self.view
            .sink
            .resolved(method.name, strategy, 0.95, INVOCATION);
    }

    fn bare_call(&self, name: &CStr, arity: c_int) {
        let view = self.view;
        if let Some(method) = self.resolve_on(view.class, name, arity) {
            self.emit_dispatch(method, view.class);
            return;
        }
        // SAFETY: The enclosing stack and import rows are borrowed from the
        // context. Import lookups may index the table but do not move rows.
        unsafe {
            for i in (0..view.enclosing_depth - 1).rev() {
                let outer = *view.enclosing.add(i as usize);
                if let Some(method) = self.resolve_on(outer, name, arity) {
                    view.sink.resolved(
                        method.name,
                        c"lsp_outer_dispatch",
                        0.92,
                        INVOCATION,
                    );
                    return;
                }
            }
            let mut row = cbm_java_type_import_row(self.ctx, name.as_ptr(), -1);
            while row >= 0 {
                let i = row as usize;
                if *view.import_kinds.add(i) == STATIC_IMPORT
                    && CStr::from_ptr(*view.import_names.add(i)) == name
                {
                    let target = *view.import_targets.add(i);
                    let target_text = CStr::from_ptr(target).to_bytes();
                    if let Some(dot) =
                        target_text.iter().rposition(|&byte| byte == b'.')
                    {
                        let owner = cbm_arena_strndup(
                            view.sink.arena.cast(),
                            target,
                            dot,
                        );
                        let mut function = self.lookup(owner, name, arity);
                        if function.is_null() && !owner.is_null() {
                            let short = short_name(&target_text[..dot]);
                            // Retry the import on directory-qualified registry
                            // types in their original row order.
                            for i in 0..view.registry_count {
                                let candidate = cbm_java_dispatch_type_at(
                                    view.sink.registry,
                                    i,
                                )
                                .name;
                                if candidate.is_null() {
                                    continue;
                                }
                                let qualified =
                                    CStr::from_ptr(candidate).to_bytes();
                                if qualified.len() > short.len() + 1
                                    && qualified
                                        [qualified.len() - short.len() - 1]
                                        == b'.'
                                    && qualified.ends_with(short)
                                {
                                    function =
                                        self.lookup(candidate, name, arity);
                                    if !function.is_null() {
                                        break;
                                    }
                                }
                            }
                        }
                        if function.is_null() {
                            view.sink.resolved(
                                target,
                                c"lsp_static_import_text",
                                0.80,
                                INVOCATION,
                            );
                        } else {
                            view.sink.resolved(
                                cbm_java_dispatch_func(function).name,
                                c"lsp_static_import",
                                0.92,
                                INVOCATION,
                            );
                        }
                        return;
                    }
                }
                row = cbm_java_type_import_row(self.ctx, name.as_ptr(), row);
            }
        }
        view.sink
            .unresolved(name.as_ptr(), c"no_enclosing_class", INVOCATION);
    }

    fn implementers(&self, interface: &CStr, method: &CStr) -> Implementers {
        let registry = self.view.sink.registry;
        let mut first = None;
        let bare = short_name(interface.to_bytes());
        // SAFETY: All rows and embedding lists are borrowed from the native
        // registry. Registry names remain live across lookups.
        unsafe {
            for i in 0..self.view.registry_count {
                let candidate = cbm_java_dispatch_type_at(registry, i);
                if candidate.is_interface
                    || candidate.is_alias
                    || candidate.name.is_null()
                {
                    continue;
                }
                if cbm_registry_lookup_method(
                    registry,
                    candidate.name,
                    method.as_ptr(),
                )
                .is_null()
                    && !names(candidate.methods).any(|name| name == method)
                {
                    continue;
                }
                let mut current = candidate.name;
                let mut subtype = false;
                for _ in 0..self.view.max_inherit_hops {
                    let row = cbm_registry_lookup_type(registry, current);
                    if row.is_null() {
                        break;
                    }
                    let mut embedded =
                        names(cbm_java_dispatch_type(row).embedded);
                    let Some(parent) = embedded.next() else { break };
                    if std::iter::once(parent).chain(embedded).any(|name| {
                        name == interface || short_name(name.to_bytes()) == bare
                    }) {
                        subtype = true;
                        break;
                    }
                    current = parent.as_ptr();
                }
                if subtype {
                    let name = CStr::from_ptr(candidate.name);
                    match first {
                        Some(previous) if previous != name => {
                            return Implementers::Many;
                        }
                        Some(_) => {}
                        None => first = Some(name),
                    }
                }
            }
        }
        first.map_or(Implementers::None, |name| Implementers::One(name.as_ptr()))
    }

    fn emit_interface(&self, owner: &CStr, name: &CStr) -> bool {
        let sink = &self.view.sink;
        match self.implementers(owner, name) {
            Implementers::None => false,
            Implementers::One(implementation) => {
                // SAFETY: The implementation and method name are both live.
                let target = unsafe {
                    let row = cbm_registry_lookup_method(
                        sink.registry,
                        implementation,
                        name.as_ptr(),
                    );
                    if row.is_null() {
                        sink.qualified(implementation, name.as_ptr())
                    } else {
                        cbm_java_dispatch_func(row).name
                    }
                };
                sink.resolved(
                    target,
                    c"lsp_interface_resolve",
                    0.85,
                    INVOCATION,
                );
                true
            }
            Implementers::Many => {
                sink.resolved(
                    sink.qualified(owner.as_ptr(), name.as_ptr()),
                    c"lsp_interface_dispatch",
                    0.80,
                    INVOCATION,
                );
                true
            }
        }
    }

    fn type_variable(&self, package: &[u8], tail: &[u8]) -> bool {
        // SAFETY: The bytes passed to ctype are unsigned char values. Each
        // native import array contains import_count entries from the context.
        unsafe {
            let uppercase = !tail.is_empty()
                && tail.iter().all(|&byte| {
                    libc::isupper(c_int::from(byte)) != 0
                        || libc::isdigit(c_int::from(byte)) != 0
                        || byte == b'_'
                });
            if !uppercase && tail.len() > 2 {
                return false;
            }
            for i in 0..self.view.import_count as usize {
                match *self.view.import_kinds.add(i) {
                    IMPORT_TYPE => {
                        let name = *self.view.import_names.add(i);
                        if !name.is_null()
                            && CStr::from_ptr(name).to_bytes() == tail
                        {
                            return false;
                        }
                    }
                    IMPORT_ON_DEMAND => {
                        let target = *self.view.import_targets.add(i);
                        if !target.is_null()
                            && CStr::from_ptr(target).to_bytes() == package
                        {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
        }
        true
    }

    fn receiver_is_external(&self, owner: &CStr) -> bool {
        let view = self.view;
        let text = owner.to_bytes();
        if view.fallback.is_null() {
            return false;
        }
        // SAFETY: The bytes passed to ctype are unsigned char values, and
        // context names and memo rows stay live for the dispatch.
        unsafe {
            if text
                .first()
                .is_none_or(|&byte| libc::islower(c_int::from(byte)) == 0)
            {
                return false;
            }
            let Some(dot) = text.windows(2).position(|pair| {
                pair[0] == b'.' && libc::isupper(c_int::from(pair[1])) != 0
            }) else {
                return false;
            };
            let package = &text[..dot];
            if self.type_variable(package, short_name(text)) {
                return false;
            }
            if !view.module.is_null() {
                let project = CStr::from_ptr(view.module)
                    .to_bytes()
                    .split(|&byte| byte == b'.')
                    .next()
                    .unwrap_or_default();
                if !project.is_empty()
                    && text.starts_with(project)
                    && text.get(project.len()) == Some(&b'.')
                {
                    return false;
                }
            }
            if !view.package.is_null()
                && CStr::from_ptr(view.package).to_bytes() == package
            {
                return false;
            }
            let prefix = cbm_arena_strndup(
                view.sink.arena.cast(),
                owner.as_ptr(),
                dot + 1,
            );
            if prefix.is_null() {
                return false;
            }
            let prefix_text = CStr::from_ptr(prefix);
            for i in 0..view.memo_count as usize {
                let key = *view.memo_names.add(i);
                if !key.is_null() && CStr::from_ptr(key) == prefix_text {
                    return *view.memo_values.add(i);
                }
            }
            let external =
                !cbm_java_registry_project_prefix_exists(view.fallback, prefix);
            let slot = (*view.memo_next % view.memo_count) as usize;
            *view.memo_next += 1;
            *view.memo_names.add(slot) = prefix;
            *view.memo_values.add(slot) = external;
            external
        }
    }

    fn instance_call(
        &self,
        object: BorrowedNode<'_>,
        name: &CStr,
        arity: c_int,
    ) {
        let sink = &self.view.sink;
        // SAFETY: Evaluation uses the live native context and tree. The
        // returned type, names, and registry rows remain live for dispatch.
        unsafe {
            let ty = cbm_java_eval_expression_action(
                self.ctx,
                object.as_raw(),
                Action::Evaluate as c_int,
            );
            let owner = method_receiver(ty).qn;
            if owner.is_null() {
                sink.unresolved(name.as_ptr(), c"no_receiver_type", INVOCATION);
                return;
            }
            let method = self.resolve_on(owner, name, arity);
            let row = cbm_registry_lookup_type(sink.registry, owner);
            let interface =
                !row.is_null() && cbm_java_dispatch_type(row).is_interface;
            if interface && self.emit_interface(CStr::from_ptr(owner), name) {
                return;
            }
            if let Some(method) = method {
                self.emit_dispatch(method, owner);
            } else if interface {
                sink.resolved(
                    sink.qualified(owner, name.as_ptr()),
                    c"lsp_interface_dispatch",
                    0.80,
                    INVOCATION,
                );
            } else if row.is_null()
                && self.receiver_is_external(CStr::from_ptr(owner))
            {
                sink.resolved(
                    sink.qualified(owner, name.as_ptr()),
                    c"lsp_external",
                    0.90,
                    INVOCATION,
                );
            } else {
                sink.unresolved(
                    sink.qualified(owner, name.as_ptr()),
                    c"no_method_match",
                    INVOCATION,
                );
            }
        }
    }
}

/// # Safety
///
/// C lends the live context and its dispatch view. The call node belongs
/// to the live source tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_resolve_invocation(
    ctx: *mut JavaContext,
    view: &DispatchView,
    call: &RawNode,
) {
    // SAFETY: Tree nodes and the context, registry, and scope all remain
    // live through resolution.
    unsafe {
        let call = BorrowedNode::from_root(call);
        let dispatch = Dispatch { ctx, view };
        let name = call
            .field(c"name")
            .map_or(null(), |node| dispatch.text(node));
        if name.is_null() {
            return;
        }
        let name = CStr::from_ptr(name);
        let arity = call
            .field(c"arguments")
            .map_or(0, |args| args.named_child_count() as c_int);
        let Some(object) = call.field(c"object") else {
            dispatch.bare_call(name, arity);
            return;
        };
        match object.kind().to_bytes() {
            b"super" => {
                let owner = if view.superclass.is_null() {
                    c"java.lang.Object".as_ptr()
                } else {
                    view.superclass
                };
                if let Some(method) = dispatch.resolve_on(owner, name, arity) {
                    view.sink.resolved(
                        method.name,
                        c"lsp_super_dispatch",
                        0.95,
                        INVOCATION,
                    );
                } else {
                    view.sink.unresolved(
                        name.as_ptr(),
                        c"super_no_match",
                        INVOCATION,
                    );
                }
                return;
            }
            b"this" => {
                if let Some(method) =
                    dispatch.resolve_on(view.class, name, arity)
                {
                    view.sink.resolved(
                        method.name,
                        c"lsp_this_dispatch",
                        0.95,
                        INVOCATION,
                    );
                } else {
                    view.sink.unresolved(
                        name.as_ptr(),
                        c"this_no_match",
                        INVOCATION,
                    );
                }
                return;
            }
            b"identifier" => {
                let spelling = dispatch.text(object);
                if !spelling.is_null()
                    && cbm_type_is_unknown(cbm_scope_lookup(
                        view.scope.cast(),
                        spelling,
                    ))
                {
                    let owner = java_resolve_type_name(ctx, spelling);
                    if let Some(method) = dispatch.resolve_on(owner, name, arity)
                    {
                        view.sink.resolved(
                            method.name,
                            c"lsp_static_call",
                            0.95,
                            INVOCATION,
                        );
                        return;
                    }
                }
            }
            _ => {}
        }
        dispatch.instance_call(object, name, arity);
    }
}
