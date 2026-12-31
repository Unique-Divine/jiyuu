//! Resolve Rust fields, methods, and one step of receiver dereferencing.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_sprintf,
    cbm_registry_lookup_type,
};
use crate::rust_imports::file_import;
use crate::rust_local_defs::{ABSTRACT, TRAIT_IMPL};
use crate::rust_path::cbm_rust_path_normalize;
use crate::rust_statement::{NAMED, TEMPLATE, cbm_rust_type_view};
use crate::ts_member_lookup::cbm_registry_lookup_method_aliased;
use crate::ts_relater::terminated;

const MAX_LOOKUP_DEPTH: c_int = 16;

#[repr(C)]
pub(super) struct RegisteredView {
    name: *const c_char,
    alias: *const c_char,
    fields: *const *const c_char,
    field_types: *const Type,
    embedded: *const *const c_char,
    pub(super) is_trait: bool,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Method {
    row: *const RegisteredFunc,
    trait_name: *const c_char,
    index: c_int,
    flags: c_uint,
}

impl Method {
    fn is_trait_impl(self) -> bool {
        self.flags & TRAIT_IMPL != 0
    }

    fn is_abstract(self) -> bool {
        self.flags & ABSTRACT != 0
    }
}

struct DerefView {
    name: *const c_char,
    first_argument: Type,
    is_template: bool,
}

type MethodVisitor = unsafe extern "C" fn(*mut c_void, &Method) -> bool;
type ImplementerVisitor =
    unsafe extern "C" fn(*mut c_void, *const RegisteredType) -> bool;

unsafe extern "C" {
    pub(super) fn cbm_rust_dispatch_type(
        row: *const RegisteredType,
    ) -> RegisteredView;
    fn cbm_rust_dispatch_fallback(
        registry: *const TypeRegistry,
    ) -> *const TypeRegistry;
    fn cbm_rust_dispatch_methods(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        method: *const c_char,
        data: *mut c_void,
        visitor: MethodVisitor,
    );
    fn cbm_rust_dispatch_implementers(
        registry: *const TypeRegistry,
        bare: *const c_char,
        data: *mut c_void,
        visitor: ImplementerVisitor,
    );
    fn cbm_rust_dispatch_memo_key(
        ctx: *mut c_void,
        site: u8,
        first: *const c_char,
        second: *const c_char,
    ) -> u64;
    fn cbm_rust_dispatch_memo_contains(ctx: *mut c_void, key: u64) -> bool;
    fn cbm_rust_dispatch_memo_insert(ctx: *mut c_void, key: u64);
}

unsafe fn deref_view(ty: Type) -> DerefView {
    // SAFETY: The type and its initialized template argument list remain live.
    unsafe {
        let view = cbm_rust_type_view(ty);
        DerefView {
            name: if matches!(view.kind, NAMED | TEMPLATE) {
                view.name
            } else {
                null()
            },
            first_argument: if view.kind == TEMPLATE
                && view.count > 0
                && !view.children.is_null()
            {
                *view.children
            } else {
                null()
            },
            is_template: view.kind == TEMPLATE,
        }
    }
}

/// # Safety
/// The registry, names, and visited rows stay live throughout the visit.
unsafe fn methods<F: FnMut(Method) -> bool>(
    registry: *const TypeRegistry,
    receiver: *const c_char,
    method: *const c_char,
    mut visit: F,
) {
    unsafe extern "C" fn visit_one<F: FnMut(Method) -> bool>(
        data: *mut c_void,
        row: &Method,
    ) -> bool {
        // SAFETY: The native loop calls back synchronously with a live row.
        unsafe { (&mut *data.cast::<F>())(*row) }
    }
    // SAFETY: The native registry and callback state are live during the loop.
    unsafe {
        cbm_rust_dispatch_methods(
            registry,
            receiver,
            method,
            std::ptr::from_mut(&mut visit).cast(),
            visit_one::<F>,
        )
    };
}

fn keep_first(slot: &mut Option<Method>, method: Method) {
    if slot.is_none_or(|previous| method.index < previous.index) {
        *slot = Some(method);
    }
}

struct Dispatch {
    ctx: *mut c_void,
    registry: *const TypeRegistry,
}

impl Dispatch {
    /// # Safety
    /// The registry and query name are live for the lookup.
    unsafe fn registered(&self, name: *const c_char) -> Option<RegisteredView> {
        // SAFETY: The row belongs to the live registry and is borrowed for the lookup.
        let row = unsafe { cbm_registry_lookup_type(self.registry, name) };
        (!row.is_null()).then(|| unsafe { cbm_rust_dispatch_type(row) })
    }

    /// # Safety
    /// The registry and query names are live, and name pointers are NUL-terminated.
    unsafe fn field(
        &self,
        qn: *const c_char,
        name: &CStr,
        depth: c_int,
    ) -> Type {
        if qn.is_null() || depth > MAX_LOOKUP_DEPTH {
            return null();
        }
        // SAFETY: Each traversal borrows the registry's live aliases and row arrays.
        unsafe {
            let Some(record) = self.registered(qn) else {
                return null();
            };
            if !record.alias.is_null() {
                return self.field(record.alias, name, depth + 1);
            }
            if !record.field_types.is_null() {
                for (index, field) in terminated(record.fields).enumerate() {
                    if CStr::from_ptr(field) == name {
                        let ty = *record.field_types.add(index);
                        if !ty.is_null() {
                            return ty;
                        }
                    }
                }
            }
            for parent in terminated(record.embedded) {
                let field = self.field(parent, name, depth + 1);
                if !field.is_null() {
                    return field;
                }
            }
        }
        null()
    }

    /// # Safety
    /// The registry, its fallback chain, and query names stay live.
    unsafe fn inherent_method(
        &self,
        receiver: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc {
        let mut registry = self.registry;
        while !registry.is_null() {
            let mut first = None;
            // SAFETY: The native loop borrows the registry and strings.
            unsafe {
                methods(registry, receiver, name, |method| {
                    if !method.is_trait_impl() {
                        keep_first(&mut first, method);
                    }
                    true
                });
                if let Some(method) = first {
                    return method.row;
                }
                registry = cbm_rust_dispatch_fallback(registry);
            }
        }
        null()
    }

    /// # Safety
    /// The registry and query names stay live for the whole lookup.
    unsafe fn inherent_aliased(
        &self,
        receiver: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc {
        // SAFETY: Every next alias is owned by the registry.
        unsafe {
            let mut method = self.inherent_method(receiver, name);
            if !method.is_null() {
                return method;
            }
            let mut record = self.registered(receiver);
            for _ in 0..16 {
                let Some(ty) = record else {
                    break;
                };
                if ty.alias.is_null() {
                    break;
                }
                method = self.inherent_method(ty.alias, name);
                if !method.is_null() {
                    return method;
                }
                record = self.registered(ty.alias);
            }
        }
        null()
    }

    /// # Safety
    /// The registry, fallback chain, and all non-null names stay live.
    unsafe fn trait_override(
        &self,
        receiver: *const c_char,
        trait_name: Option<&CStr>,
        name: *const c_char,
    ) -> Result<*const RegisteredFunc, ()> {
        let mut registry = self.registry;
        // SAFETY: All visited names and rows remain owned by the registry.
        unsafe {
            while !registry.is_null() {
                let mut first = None;
                let mut matched = None;
                let mut ambiguous = false;
                methods(registry, receiver, name, |method| {
                    if !method.is_trait_impl() || method.trait_name.is_null() {
                        return true;
                    }
                    let provenance = CStr::from_ptr(method.trait_name);
                    if let Some(required) = trait_name
                        && required != provenance
                    {
                        return true;
                    }
                    if matched.is_some_and(|previous| previous != provenance) {
                        ambiguous = true;
                        return false;
                    }
                    matched = Some(provenance);
                    keep_first(&mut first, method);
                    true
                });
                if ambiguous {
                    return Err(());
                }
                if let Some(method) = first {
                    return Ok(method.row);
                }
                registry = cbm_rust_dispatch_fallback(registry);
            }
        }
        Ok(null())
    }

    /// # Safety
    /// The registry, fallback chain, and names stay live.
    unsafe fn trait_method(
        &self,
        trait_name: *const c_char,
        name: *const c_char,
        allow_abstract: bool,
    ) -> *const RegisteredFunc {
        let mut registry = self.registry;
        // SAFETY: The native registry and callback state stay live.
        unsafe {
            while !registry.is_null() {
                let mut default = None;
                let mut any = None;
                methods(registry, trait_name, name, |method| {
                    if !method.is_trait_impl() {
                        keep_first(&mut any, method);
                        if !method.is_abstract() {
                            keep_first(&mut default, method);
                        }
                    }
                    true
                });
                if let Some(method) =
                    default.or(if allow_abstract { any } else { None })
                {
                    return method.row;
                }
                registry = cbm_rust_dispatch_fallback(registry);
            }
        }
        null()
    }

    /// # Safety
    /// The registry and query names stay live throughout the lookup.
    unsafe fn member(
        &self,
        receiver: *const c_char,
        name: *const c_char,
        depth: c_int,
    ) -> *const RegisteredFunc {
        if depth > MAX_LOOKUP_DEPTH {
            return null();
        }
        // SAFETY: Each lookup borrows the registry or a string it owns.
        unsafe {
            let method = self.inherent_aliased(receiver, name);
            if !method.is_null() {
                return method;
            }
            match self.trait_override(receiver, None, name) {
                Err(()) => return null(),
                Ok(method) if !method.is_null() => return method,
                Ok(_) => {}
            }
            let Some(record) = self.registered(receiver) else {
                return null();
            };
            if !record.alias.is_null() {
                let method = self.member(record.alias, name, depth + 1);
                if !method.is_null() {
                    return method;
                }
            }
            for parent in terminated(record.embedded) {
                let text = CStr::from_ptr(parent).to_bytes();
                if text.starts_with(b"DerefTarget:") {
                    continue;
                }
                let parent = if text.starts_with(b"Bound:") {
                    parent.add(b"Bound:".len())
                } else {
                    parent
                };
                let method = self.member(parent, name, depth + 1);
                if !method.is_null() {
                    return method;
                }
            }
        }
        null()
    }

    /// # Safety
    /// The context, registry, fallback chain and query names stay live.
    unsafe fn dispatch(
        &self,
        receiver: *const c_char,
        name: *const c_char,
    ) -> (*const RegisteredFunc, c_int, bool) {
        // SAFETY: Results and provenance names borrow the live registry.
        unsafe {
            let receiver_type = self.registered(receiver);
            if receiver_type.as_ref().is_some_and(|ty| ty.is_trait) {
                let method = self.trait_method(receiver, name, true);
                return if method.is_null() {
                    (null(), 0, false)
                } else {
                    (method, 2, true)
                };
            }
            let inher = self.inherent_aliased(receiver, name);
            if !inher.is_null() {
                return (inher, 1, false);
            }
            let memo = cbm_rust_dispatch_memo_key(self.ctx, 1, receiver, name);
            if memo != 0 && cbm_rust_dispatch_memo_contains(self.ctx, memo) {
                return (null(), 0, false);
            }
            match self.trait_override(receiver, None, name) {
                Err(()) => return (null(), 2, false),
                Ok(method) if !method.is_null() => return (method, 1, true),
                Ok(_) => {}
            }
            let mut default = null();
            let mut provenance = None;
            if let Some(ty) = receiver_type {
                for trait_name in terminated(ty.embedded) {
                    let trait_text = CStr::from_ptr(trait_name);
                    if trait_text.to_bytes().starts_with(b"DerefTarget:")
                        || trait_text.to_bytes().starts_with(b"Bound:")
                        || !self
                            .registered(trait_name)
                            .is_some_and(|trait_ty| trait_ty.is_trait)
                    {
                        continue;
                    }
                    let method = self.trait_method(trait_name, name, false);
                    if !method.is_null() {
                        if provenance.is_some_and(|prev| prev != trait_text) {
                            return (null(), 2, false);
                        }
                        provenance = Some(trait_text);
                        default = method;
                    }
                }
            }
            if !default.is_null() {
                return (default, 1, true);
            }
            if memo != 0 {
                cbm_rust_dispatch_memo_insert(self.ctx, memo);
            }
        }
        (null(), 0, false)
    }

    /// # Safety
    /// The context, registry, fallback chain and query names stay live.
    unsafe fn sole_implementer(
        &self,
        trait_name: &CStr,
        name: *const c_char,
    ) -> (*const RegisteredFunc, c_int) {
        struct Search<'a> {
            dispatch: &'a Dispatch,
            trait_name: &'a CStr,
            method_name: *const c_char,
            first: *const RegisteredFunc,
            first_name: *const c_char,
            count: c_int,
        }

        unsafe extern "C" fn visit(
            data: *mut c_void,
            row: *const RegisteredType,
        ) -> bool {
            // SAFETY: The native loop calls synchronously and lends a live registry row.
            unsafe {
                let search = &mut *data.cast::<Search<'_>>();
                let ty = cbm_rust_dispatch_type(row);
                if ty.name.is_null()
                    || !terminated(ty.embedded)
                        .any(|name| CStr::from_ptr(name) == search.trait_name)
                {
                    return true;
                }
                let picked = search
                    .dispatch
                    .trait_override(
                        ty.name,
                        Some(search.trait_name),
                        search.method_name,
                    )
                    .unwrap_or(null());
                if search.first_name.is_null() {
                    search.first = picked;
                    search.first_name = ty.name;
                    search.count = 1;
                } else if CStr::from_ptr(search.first_name)
                    != CStr::from_ptr(ty.name)
                {
                    search.count = 2;
                    return false;
                }
                true
            }
        }

        // SAFETY: The memo and registry are borrowed for this synchronous search.
        unsafe {
            let memo = cbm_rust_dispatch_memo_key(
                self.ctx,
                2,
                trait_name.as_ptr(),
                name,
            );
            if memo != 0 && cbm_rust_dispatch_memo_contains(self.ctx, memo) {
                return (null(), 0);
            }
            let bytes = trait_name.to_bytes();
            let start = bytes
                .iter()
                .rposition(|&byte| byte == b'.')
                .map_or(0, |dot| dot + 1);
            let bare = trait_name.as_ptr().add(start);
            let mut search = Search {
                dispatch: self,
                trait_name,
                method_name: name,
                first: null(),
                first_name: null(),
                count: 0,
            };
            cbm_rust_dispatch_implementers(
                self.registry,
                bare,
                std::ptr::from_mut(&mut search).cast(),
                visit,
            );
            if memo != 0 && search.count == 0 {
                cbm_rust_dispatch_memo_insert(self.ctx, memo);
            }
            (
                if search.count == 1 {
                    search.first
                } else {
                    null()
                },
                search.count,
            )
        }
    }
}

fn derefs_to_first_arg(name: &[u8]) -> bool {
    matches!(
        name,
        b"alloc.boxed.Box"
            | b"std.boxed.Box"
            | b"alloc.rc.Rc"
            | b"std.rc.Rc"
            | b"alloc.sync.Arc"
            | b"std.sync.Arc"
            | b"core.cell.RefCell"
            | b"std.cell.RefCell"
            | b"core.cell.Cell"
            | b"std.cell.Cell"
            | b"std.sync.MutexGuard"
            | b"std.sync.RwLockReadGuard"
            | b"std.sync.RwLockWriteGuard"
            | b"core.pin.Pin"
    )
}

/// # Safety
/// A non-null type name must be a live C string.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_derefs_to_first_arg(
    type_name: *const c_char,
) -> bool {
    // SAFETY: The null check guards the string read.
    !type_name.is_null()
        && derefs_to_first_arg(unsafe { CStr::from_ptr(type_name) }.to_bytes())
}

/// # Safety
/// The arena, registry, and type remain live for this call.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_deref_step(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    ty: Type,
) -> Type {
    // SAFETY: The input type and every registered target belong to the live caller.
    unsafe {
        let view = deref_view(ty);
        if view.name.is_null() {
            return null();
        }
        let smart_pointer =
            derefs_to_first_arg(CStr::from_ptr(view.name).to_bytes());
        if view.is_template {
            return if smart_pointer {
                view.first_argument
            } else {
                null()
            };
        }
        if !smart_pointer {
            let dispatch = Dispatch {
                ctx: std::ptr::null_mut(),
                registry,
            };
            if let Some(record) = dispatch.registered(view.name) {
                for parent in terminated(record.embedded) {
                    if CStr::from_ptr(parent)
                        .to_bytes()
                        .starts_with(b"DerefTarget:")
                    {
                        return cbm_type_named(
                            arena.cast(),
                            parent.add(b"DerefTarget:".len()),
                        );
                    }
                }
            }
        }
    }
    null()
}

/// # Safety
/// The registry and non-null query names remain live through the lookup.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_lookup_field(
    registry: *const TypeRegistry,
    receiver: *const c_char,
    name: *const c_char,
    depth: c_int,
) -> Type {
    if name.is_null() {
        return null();
    }
    // SAFETY: The caller lends a live registry and query strings.
    unsafe {
        Dispatch {
            ctx: std::ptr::null_mut(),
            registry,
        }
        .field(receiver, CStr::from_ptr(name), depth)
    }
}

/// # Safety
/// The registry and any non-null query strings remain live through the lookup.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_lookup_method(
    registry: *const TypeRegistry,
    receiver: *const c_char,
    name: *const c_char,
) -> *const RegisteredFunc {
    if receiver.is_null() || name.is_null() {
        return null();
    }
    // SAFETY: The caller lends a live registry and query strings.
    unsafe {
        Dispatch {
            ctx: std::ptr::null_mut(),
            registry,
        }
        .member(receiver, name, 0)
    }
}

/// A method from this file's `impl` for a type that it imports. The graph
/// files it under this module, `shop.pass.Node.key`, not under the type.
///
/// # Safety
/// The context, arena, registry, and any non-null strings are live.
pub(super) unsafe fn cbm_rust_local_impl_method(
    ctx: *mut c_void,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: *const c_char,
    receiver: *const c_char,
    name: *const c_char,
) -> *const RegisteredFunc {
    if module.is_null() || receiver.is_null() || name.is_null() {
        return null();
    }
    // SAFETY: The caller lends a live context, registry and query strings.
    unsafe {
        let path = CStr::from_ptr(receiver).to_bytes();
        let Some(dot) = path.iter().rposition(|&byte| byte == b'.') else {
            return null();
        };
        let short = receiver.add(dot + 1);
        // An `impl` sees the file's own imports, not those of an inline module.
        // Without this import, the file means another type by the short name.
        let import = file_import(ctx, short);
        if import.is_null()
            || CStr::from_ptr(cbm_rust_path_normalize(arena.cast(), import))
                != CStr::from_ptr(receiver)
        {
            return null();
        }
        let local =
            cbm_arena_sprintf(arena, ffi_output::c_str(c"%s.%s"), module, short);
        cbm_registry_lookup_method_aliased(registry, local, name)
    }
}

/// # Safety
/// The registry and any non-null query strings remain live through the lookup.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_lookup_method_in_trait(
    registry: *const TypeRegistry,
    trait_name: *const c_char,
    name: *const c_char,
    allow_abstract: bool,
) -> *const RegisteredFunc {
    if trait_name.is_null() || name.is_null() {
        return null();
    }
    // SAFETY: The caller lends a live registry and query strings.
    unsafe {
        Dispatch {
            ctx: std::ptr::null_mut(),
            registry,
        }
        .trait_method(trait_name, name, allow_abstract)
    }
}

/// # Safety
/// The context, registry, and query strings stay live. Non-null outputs must
/// be writable through this call.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_resolve_trait_method(
    ctx: *mut c_void,
    registry: *const TypeRegistry,
    receiver: *const c_char,
    name: *const c_char,
    out_count: *mut c_int,
    out_trait_dispatch: *mut bool,
) -> *const RegisteredFunc {
    // SAFETY: The context lends the registry and its memo exclusively for the lookup.
    let (method, count, is_trait) =
        if ctx.is_null() || receiver.is_null() || name.is_null() {
            (null(), 0, false)
        } else {
            unsafe { Dispatch { ctx, registry }.dispatch(receiver, name) }
        };
    if !out_count.is_null() {
        unsafe { ffi_output::write(out_count, count) };
    }
    if !out_trait_dispatch.is_null() {
        unsafe { ffi_output::write(out_trait_dispatch, is_trait) };
    }
    method
}

/// # Safety
/// The context, registry, and query strings stay live. A non-null count must
/// be writable through this call.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_find_sole_trait_impl(
    ctx: *mut c_void,
    registry: *const TypeRegistry,
    trait_name: *const c_char,
    name: *const c_char,
    out_count: *mut c_int,
) -> *const RegisteredFunc {
    // SAFETY: The context lends the registry and its memo exclusively for the lookup.
    let (method, count) =
        if ctx.is_null() || trait_name.is_null() || name.is_null() {
            (null(), 0)
        } else {
            unsafe {
                Dispatch { ctx, registry }
                    .sole_implementer(CStr::from_ptr(trait_name), name)
            }
        };
    if !out_count.is_null() {
        unsafe { ffi_output::write(out_count, count) };
    }
    method
}
