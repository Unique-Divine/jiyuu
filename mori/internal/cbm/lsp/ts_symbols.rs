//! Lexical bindings and exact symbol lookup for the TypeScript resolver.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    RegisteredFunc, TypeRegistry, cbm_arena_alloc, cbm_registry_lookup_func,
    cbm_registry_lookup_type,
};
use crate::node_helpers::cbm_node_text;

use crate::ts_relater::{INTERSECTION, NAMED, TEMPLATE, UNION, ViewType};
use crate::ts_type_text::ffi::{
    cbm_type_intersection, cbm_type_template, cbm_type_union, mark_written,
};

#[repr(C)]
pub(crate) struct Scope {
    pub(crate) parent: *const Scope,
}

// The PHP resolver modules declare cbm_scope_lookup with an untyped
// `*const c_void` scope; this module names the same C `CBMScope` as `Scope`.
// Both are pointers to one C struct, so the ABI is identical.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    pub(crate) fn cbm_scope_lookup(
        scope: *const c_void,
        name: *const c_char,
    ) -> Type;
    pub(crate) fn cbm_scope_lookup_local(
        scope: *const Scope,
        name: *const c_char,
    ) -> *const c_void;
}

type Join = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
) -> *const c_char;
type ImportRow =
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type Signature = unsafe extern "C" fn(*const RegisteredFunc) -> Type;

#[repr(C)]
pub(crate) struct Context {
    native: *mut c_void,
    arena: *mut c_void,
    scope: *const Scope,
    pub(crate) registry: *const TypeRegistry,
    pub(crate) module_qn: *const c_char,
    import_names: *const *const c_char,
    import_modules: *const *const c_char,
    import_count: c_int,
    alias_names: *const *const c_char,
    alias_exports: *const *const c_char,
    alias_count: c_int,
    join: Join,
    import_row: ImportRow,
    signature: Signature,
}

impl Context {
    pub(crate) fn has_binding(&self, name: *const c_char) -> bool {
        // SAFETY: The lookup borrows this resolver's lexical scopes and name.
        !unsafe { scope_binding_owner(self.scope, name) }.is_null()
    }

    fn named(&self, name: *const c_char) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_named(self.arena, name) }
    }

    pub(crate) fn joined(
        &self,
        scope: *const c_char,
        name: *const c_char,
    ) -> *const c_char {
        // SAFETY: Both names are live and the callback stores its result in the arena.
        unsafe { (self.join)(self.arena, scope, name) }
    }

    fn function(&self, name: *const c_char) -> *const RegisteredFunc {
        // SAFETY: The resolver keeps the registry and optional name live.
        unsafe { cbm_registry_lookup_func(self.registry, name) }
    }

    fn has_type(&self, name: *const c_char) -> bool {
        // SAFETY: The resolver keeps the registry and optional name live.
        !unsafe { cbm_registry_lookup_type(self.registry, name) }.is_null()
    }

    fn signature(&self, name: *const c_char) -> Type {
        let function = self.function(name);
        // SAFETY: The callback accepts null or an unchanged registry row.
        unsafe { (self.signature)(function) }
    }

    pub(crate) fn alias(&self, local: *const c_char) -> *const c_char {
        // SAFETY: The caller lends the local name and both parallel alias arrays.
        unsafe {
            import_export_name(
                self.alias_names,
                self.alias_exports,
                self.alias_count,
                local,
            )
        }
    }

    fn imported_qn(
        &self,
        module: *const c_char,
        name: *const c_char,
    ) -> *const c_char {
        if module.is_null() || name.is_null() {
            return null();
        }
        let joined = self.joined(module, name);
        // SAFETY: Both strings came from the resolver's live arena or constants.
        let (module_text, name_text) = unsafe {
            (
                CStr::from_ptr(module).to_bytes(),
                CStr::from_ptr(name).to_bytes(),
            )
        };
        // An import value can already include the symbol name. Prefer a
        // registered compound name when the final segment is ambiguous.
        let is_ambiguous = module_text
            .strip_suffix(name_text)
            .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with(b"."));
        if is_ambiguous
            && (joined.is_null()
                || (!self.has_type(joined) && self.function(joined).is_null()))
        {
            module
        } else {
            joined
        }
    }

    pub(crate) fn import_modules(
        &self,
        name: &CStr,
    ) -> impl Iterator<Item = *const c_char> {
        let mut row = -1;
        std::iter::from_fn(move || {
            loop {
                // SAFETY: The C import index yields rows from the live parallel arrays.
                row = unsafe {
                    (self.import_row)(self.native, name.as_ptr(), row)
                };
                if row < 0 || row >= self.import_count {
                    return None;
                }
                if self.import_names.is_null() || self.import_modules.is_null() {
                    continue;
                }
                // SAFETY: The returned index is within both borrowed arrays.
                let (local, module) = unsafe {
                    (
                        *self.import_names.add(row as usize),
                        *self.import_modules.add(row as usize),
                    )
                };
                if !local.is_null()
                    && !module.is_null()
                    && unsafe { CStr::from_ptr(local) } == name
                {
                    return Some(module);
                }
            }
        })
    }

    pub(crate) fn identifier(&self, name: &CStr) -> Type {
        // SAFETY: The caller lends the live lexical scopes and input name.
        let scoped =
            unsafe { cbm_scope_lookup(self.scope.cast(), name.as_ptr()) };
        if !unsafe { scope_binding_owner(self.scope, name.as_ptr()) }.is_null() {
            return if scoped.is_null() {
                unsafe { cbm_type_unknown() }
            } else {
                scoped
            };
        }
        if let Some(module) = self.import_modules(name).next() {
            let qn = self.imported_qn(module, self.alias(name.as_ptr()));
            let signature = self.signature(qn);
            if !signature.is_null() {
                return signature;
            }
            return self.named(if self.has_type(qn) { qn } else { module });
        }
        if !self.module_qn.is_null() {
            let qn = self.joined(self.module_qn, name.as_ptr());
            if self.has_type(qn) {
                return self.named(qn);
            }
            let signature = self.signature(qn);
            if !signature.is_null() {
                return signature;
            }
        }
        if self.has_type(name.as_ptr()) {
            return self.named(name.as_ptr());
        }
        let signature = self.signature(name.as_ptr());
        if !signature.is_null() {
            signature
        } else {
            unsafe { cbm_type_unknown() }
        }
    }

    fn exact_imported(&self, name: &CStr) -> *const RegisteredFunc {
        if self.registry.is_null()
            || !unsafe { scope_binding_owner(self.scope, name.as_ptr()) }
                .is_null()
        {
            return null();
        }
        let mut matched: Option<&CStr> = None;
        for module in self.import_modules(name) {
            // SAFETY: Each matching import lends a non-null module name.
            let module = unsafe { CStr::from_ptr(module) };
            if matched.is_some_and(|previous| previous != module) {
                return null();
            }
            matched = Some(module);
        }
        let Some(module) = matched else { return null() };
        let qn = self.imported_qn(module.as_ptr(), self.alias(name.as_ptr()));
        if qn.is_null() {
            null()
        } else {
            self.function(qn)
        }
    }
}

/// # Safety
/// Non-null inputs borrow the scope chain and a C string for this call.
/// An unknown local still owns its name and blocks import promotion.
unsafe fn scope_binding_owner(
    mut scope: *const Scope,
    name: *const c_char,
) -> *const Scope {
    if name.is_null() {
        return null();
    }
    // SAFETY: The caller lends the live scope chain, and the parent is its first field.
    while let Some(frame) = unsafe { scope.as_ref() } {
        if !unsafe { cbm_scope_lookup_local(scope, name) }.is_null() {
            return scope;
        }
        scope = frame.parent;
    }
    null()
}

/// # Safety
/// Both arrays borrow count live alias rows and local is null or a C string.
unsafe fn import_export_name(
    names: *const *const c_char,
    exports: *const *const c_char,
    count: c_int,
    local: *const c_char,
) -> *const c_char {
    if local.is_null() {
        return local;
    }
    // SAFETY: The caller lends the name and the two arrays for this call.
    unsafe {
        let name = CStr::from_ptr(local);
        for i in 0..count.max(0) as usize {
            if CStr::from_ptr(*names.add(i)) == name {
                return *exports.add(i);
            }
        }
    }
    local
}

/// # Safety
/// Context and names are borrowed from the live resolver for the call.
// Only an exact current-module QN proves a same-file function value.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_ts_exact_same_module_function(
    ctx: &Context,
    name: *const c_char,
) -> *const RegisteredFunc {
    if ctx.registry.is_null()
        || ctx.module_qn.is_null()
        || name.is_null()
        || !unsafe { scope_binding_owner(ctx.scope, name) }.is_null()
    {
        return null();
    }
    let qn = ctx.joined(ctx.module_qn, name);
    if qn.is_null() {
        null()
    } else {
        ctx.function(qn)
    }
}

/// # Safety
/// Context and names are borrowed from the live resolver for the call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_ts_exact_imported_function(
    ctx: &Context,
    name: *const c_char,
) -> *const RegisteredFunc {
    if name.is_null() {
        return null();
    }
    // SAFETY: The caller lends the non-null lookup name.
    ctx.exact_imported(unsafe { CStr::from_ptr(name) })
}

/// # Safety
/// Context and names are borrowed from the live resolver for the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_type_of_identifier(
    ctx: &Context,
    name: *const c_char,
) -> Type {
    if name.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    // SAFETY: The caller lends the non-null lookup name.
    ctx.identifier(unsafe { CStr::from_ptr(name) })
}

/// # Safety
/// A non-null built-in name must point to a live C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_builtin_wrapper_class(
    name: *const c_char,
) -> *const c_char {
    if name.is_null() {
        return null();
    }
    // SAFETY: The caller lends the non-null built-in name.
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"string" => c"String".as_ptr(),
        b"number" => c"Number".as_ptr(),
        b"boolean" => c"Boolean".as_ptr(),
        b"bigint" => c"BigInt".as_ptr(),
        b"symbol" => c"Symbol".as_ptr(),
        _ => null(),
    }
}

#[repr(C)]
pub(crate) struct ImportModule {
    pub(crate) module: *const c_char,
    matched: bool,
}

type ResolveSymbol = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    RawNode,
) -> *const RegisteredFunc;

impl Context {
    pub(crate) fn import_module(&self, name: Option<&CStr>) -> ImportModule {
        let mut result = ImportModule {
            module: null(),
            matched: false,
        };
        let Some(name) = name else {
            return result;
        };
        for module in self.import_modules(name) {
            result.matched = true;
            // SAFETY: Valid import rows borrow NUL-terminated names from C.
            if !result.module.is_null()
                && unsafe { CStr::from_ptr(result.module) }
                    != unsafe { CStr::from_ptr(module) }
            {
                result.module = null();
                break;
            }
            result.module = module;
        }
        result
    }

    fn new_bare_class(&self, name: &CStr) -> Type {
        if self.module_qn.is_null() {
            return self.named(name.as_ptr());
        }
        let local = self.joined(self.module_qn, name.as_ptr());
        if self.has_type(local) {
            return self.named(local);
        }
        let import = self.import_module(Some(name));
        if !import.module.is_null() {
            return self.named(
                self.imported_qn(import.module, self.alias(name.as_ptr())),
            );
        }
        self.named(local)
    }
}

/// # Safety
/// C lends the context, the constructor AST, and the source it borrows.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_new_expression_type(
    context: &Context,
    source: *const c_char,
    node: RawNode,
) -> Type {
    // SAFETY: The constructor and its copied token reference live resolver data.
    unsafe {
        let Some(constructor) = node.field(c"constructor") else {
            return null();
        };
        let name = cbm_node_text(context.arena, constructor, source);
        if name.is_null() {
            return null();
        }
        let c_name = CStr::from_ptr(name);
        if c_name.to_bytes().contains(&b'.') {
            context.named(name)
        } else {
            context.new_bare_class(c_name)
        }
    }
}

/// # Safety
/// C lends the live context, names, argument AST, and symbol selector.
/// An optional matched output points to writable storage.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_lookup_namespace_call(
    context: *const Context,
    object: *const c_char,
    method: *const c_char,
    args: RawNode,
    matched: *mut bool,
    resolve: ResolveSymbol,
) -> *const RegisteredFunc {
    // SAFETY: The context and optional output are live for this call.
    unsafe {
        let mut is_import = false;
        let target = if let Some(context) = context.as_ref()
            && !object.is_null()
        {
            let imported = context.import_module(Some(CStr::from_ptr(object)));
            is_import = imported.matched;
            let module = if imported.matched {
                imported.module
            } else if !context.module_qn.is_null() {
                context.joined(context.module_qn, object)
            } else {
                null()
            };
            if module.is_null() {
                null()
            } else {
                resolve(context.native, module, method, args)
            }
        } else {
            null()
        };
        if let Some(matched) = matched.as_mut() {
            *matched = is_import;
        }
        target
    }
}

impl Context {
    fn resolve_type_imports(&self, ty: Type, view_type: ViewType) -> Type {
        if ty.is_null() {
            return ty;
        }
        // SAFETY: The type is live in the resolver's arena.
        let shape = unsafe { view_type(ty) };
        if shape.kind == NAMED {
            let Some(name) = shape.name() else {
                return ty;
            };
            let full = name.to_bytes();
            let bare = match full.iter().rposition(|&byte| byte == b'.') {
                Some(dot) => CStr::from_bytes_with_nul(
                    &name.to_bytes_with_nul()[dot + 1..],
                )
                .expect("suffix of a C string has one terminator"),
                None => {
                    if !self.module_qn.is_null() {
                        let local = self.joined(self.module_qn, name.as_ptr());
                        if self.has_type(local) {
                            return self.named(local);
                        }
                    }
                    name
                }
            };
            return self.import_modules(bare).next().map_or(ty, |module| {
                self.named(self.imported_qn(module, self.alias(bare.as_ptr())))
            });
        }
        if !matches!(shape.kind, TEMPLATE | UNION | INTERSECTION)
            || shape.children.is_null()
            || shape.count <= 0
        {
            return ty;
        }

        let count = shape.count as usize + 1;
        let Some(bytes) = count.checked_mul(size_of::<Type>()) else {
            return ty;
        };
        // SAFETY: The resolver lends an arena that remains live through the recursion.
        let args =
            unsafe { cbm_arena_alloc(self.arena.cast(), bytes).cast::<Type>() };
        if args.is_null() {
            return ty;
        }
        for (index, &child) in shape.children().iter().enumerate() {
            let resolved = self.resolve_type_imports(child, view_type);
            // SAFETY: Only initialized child pointers are written within the allocation.
            unsafe { args.add(index).write(resolved) };
        }
        // SAFETY: The list has exactly shape.count initialized entries and a terminator.
        unsafe {
            args.add(count - 1).write(null());
            mark_written(slice::from_raw_parts(args, count));
            match shape.kind {
                TEMPLATE => {
                    cbm_type_template(self.arena, shape.name, args, shape.count)
                }
                UNION => cbm_type_union(self.arena, args, shape.count),
                _ => cbm_type_intersection(self.arena, args, shape.count),
            }
        }
    }
}

/// # Safety
/// C lends a live context, optional arena type, and a reader for native types.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_rewrite_import_types(
    ctx: *const Context,
    ty: Type,
    view_type: ViewType,
) -> Type {
    // SAFETY: The pointer is either null or borrowed for the recursive walk.
    unsafe { ctx.as_ref() }
        .map_or(ty, |ctx| ctx.resolve_type_imports(ty, view_type))
}

#[repr(C)]
struct RawUsage {
    name: *const c_char,
    caller: *const c_char,
    lexical_scope_id: u32,
    start: u32,
    end: u32,
    kind: u32,
    origin: u32,
    may_be_reference: bool,
    blocked: bool,
    local_shadow: bool,
    member_access: bool,
}

/// # Safety
/// C lends an exclusive live usage array, lexical scope chain and syntax node.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_block_shadowed_usage(
    scope: *const Scope,
    usages: *mut RawUsage,
    count: c_int,
    name: *const c_char,
    caller: *const c_char,
    site: RawNode,
) {
    if usages.is_null()
        || count <= 0
        || name.is_null()
        || caller.is_null()
        || site.is_null()
    {
        return;
    }
    // SAFETY: All pointers borrow the resolver, source tree and exact usage rows.
    unsafe {
        let owner = scope_binding_owner(scope, name);
        if owner.is_null() {
            return;
        }
        let range = site.range();
        let name = CStr::from_ptr(name);
        let caller = CStr::from_ptr(caller);
        for row in slice::from_raw_parts_mut(usages, count as usize) {
            if row.kind == 0
                && row.may_be_reference
                && !row.name.is_null()
                && !row.caller.is_null()
                && CStr::from_ptr(row.name) == name
                && CStr::from_ptr(row.caller) == caller
                && row.start as usize == range.start
                && row.end as usize == range.end
            {
                row.blocked = true;
                row.local_shadow = !(*owner).parent.is_null();
                return;
            }
        }
    }
}
