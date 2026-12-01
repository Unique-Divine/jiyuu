//! Bind Python module definitions and select registry entries visible in the module.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_sprintf, cbm_registry_lookup_func,
};
use crate::python_expression::{
    Expression, Kind, Native as ExpressionNative, unknown,
};

use crate::python_module_lookup::cbm_registry_is_module;

type Context = *mut c_void;
type Name = *const c_char;
type Scope = *mut c_void;
type Remember = unsafe extern "C" fn(Context, Scope, *const RawNode) -> bool;

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_collect_root_classes(
    context: Context,
    set: Scope,
    root: &RawNode,
    remember: Remember,
) -> bool {
    if root.is_null() {
        return true;
    }
    // SAFETY: C lends the source tree for the duration of this walk.
    let root = unsafe { BorrowedNode::from_root(root) };
    for node in root.named_children() {
        let definition = if node.kind().to_bytes() == b"decorated_definition" {
            node.field(c"definition")
        } else {
            Some(node)
        };
        if let Some(definition) = definition
            && definition.kind().to_bytes() == b"class_definition"
        {
            let Some(name) = definition.field(c"name") else {
                return false;
            };
            // SAFETY: The name points into the live source tree and the set belongs to C.
            if !unsafe { remember(context, set, name.as_raw()) } {
                return false;
            }
        }
    }
    true
}

fn module_member<'name>(
    name: &'name CStr,
    module: &CStr,
) -> Option<&'name [u8]> {
    name.to_bytes()
        .strip_prefix(module.to_bytes())?
        .strip_prefix(b".")
}

fn function_local(
    registry: *const TypeRegistry,
    name: &[u8],
    module_len: usize,
) -> bool {
    let mut scope = [0u8; 512];
    if name.len() >= scope.len() {
        return false;
    }
    scope[..name.len()].copy_from_slice(name);
    let mut end = name.len();
    while let Some(dot) = scope[..end].iter().rposition(|&byte| byte == b'.')
        && dot > module_len
    {
        scope[dot] = 0;
        // SAFETY: The prefix ends in an initialized NUL, and the registry only borrows it.
        let registered = unsafe {
            ffi_output::written(scope.as_ptr(), dot + 1);
            cbm_registry_lookup_func(registry, scope.as_ptr().cast())
        };
        if !registered.is_null() {
            return true;
        }
        end = dot;
    }
    false
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_external_class_visible(
    registry: *const TypeRegistry,
    module: Name,
    qualified: Name,
    short_name: Name,
    package: bool,
    defined: *const c_void,
    contains: unsafe extern "C" fn(*const c_void, Name) -> bool,
) -> bool {
    if qualified.is_null() || short_name.is_null() {
        return false;
    }
    // SAFETY: The C resolver owns the module and candidate names.
    let (module, qualified) =
        unsafe { (CStr::from_ptr(module), CStr::from_ptr(qualified)) };
    let Some(suffix) = module_member(qualified, module) else {
        return false;
    };
    // SAFETY: The defined-name set and candidate name belong to the current file.
    if unsafe { contains(defined, short_name) }
        || (package && suffix.contains(&b'.'))
    {
        return false;
    }
    !function_local(registry, qualified.to_bytes(), module.to_bytes().len())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_wildcard_binding(
    module: Name,
    qualified: Name,
    short_name: Name,
    receiver: Name,
) -> Name {
    if qualified.is_null() || !receiver.is_null() {
        return std::ptr::null();
    }
    // SAFETY: The C resolver owns the module and candidate names.
    let (module, qualified) =
        unsafe { (CStr::from_ptr(module), CStr::from_ptr(qualified)) };
    let Some(suffix) = module_member(qualified, module) else {
        return std::ptr::null();
    };
    if suffix.is_empty() || suffix.contains(&b'.') {
        return std::ptr::null();
    }
    if short_name.is_null() {
        suffix.as_ptr().cast()
    } else {
        short_name
    }
}

unsafe extern "C" {
    fn cbm_registry_type_shadowed(
        head: *const TypeRegistry,
        link: *const TypeRegistry,
        ordinal: c_int,
    ) -> bool;
}

type VisitRow = unsafe extern "C" fn(
    *mut c_void,
    *const TypeRegistry,
    c_int,
    Name,
    Name,
    Name,
);
type VisitName = unsafe extern "C" fn(*mut c_void, Name);

#[repr(C)]
struct ModuleRowsNative {
    defined_classes: unsafe extern "C" fn(Context, &RawNode) -> Scope,
    contains: unsafe extern "C" fn(*const c_void, Name) -> bool,
    visit:
        unsafe extern "C" fn(Context, bool, bool, *mut c_void, VisitRow) -> u64,
    record: unsafe extern "C" fn(bool, u64),
    bind: unsafe extern "C" fn(Context, Name, Type),
    disable_proof: unsafe extern "C" fn(Context),
}

struct ExternalClasses<'a> {
    context: Context,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: Name,
    package: bool,
    defined: Scope,
    native: &'a ModuleRowsNative,
}

unsafe extern "C" fn bind_external_class(
    state: *mut c_void,
    link: *const TypeRegistry,
    ordinal: c_int,
    qualified: Name,
    name: Name,
    _receiver: Name,
) {
    // SAFETY: The cursor calls synchronously while the registry and bind state are live.
    unsafe {
        let state = &*state.cast::<ExternalClasses<'_>>();
        if !cbm_registry_type_shadowed(state.registry, link, ordinal)
            && mori_py_external_class_visible(
                state.registry,
                state.module,
                qualified,
                name,
                state.package,
                state.defined,
                state.native.contains,
            )
        {
            let ty = cbm_type_named(state.arena.cast(), qualified);
            (state.native.bind)(state.context, name, ty);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_bind_external_module_classes(
    context: Context,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    module: Name,
    file: Name,
    root: &RawNode,
    native: &ModuleRowsNative,
) {
    if registry.is_null() || module.is_null() {
        return;
    }
    // SAFETY: C lends the file tree, context, and registry for the synchronous visit.
    unsafe {
        let defined = (native.defined_classes)(context, root);
        if defined.is_null() {
            // No external class is proven undeclared without the complete set.
            (native.disable_proof)(context);
            return;
        }
        let package =
            !file.is_null() && CStr::from_ptr(file) != CStr::from_ptr(module);
        let mut state = ExternalClasses {
            context,
            arena,
            registry,
            module,
            package,
            defined,
            native,
        };
        let visits = (native.visit)(
            context,
            false,
            package,
            ptr::from_mut(&mut state).cast(),
            bind_external_class,
        );
        (native.record)(false, visits);
    }
}

struct WildcardBindings<'a> {
    context: Context,
    module: Name,
    native: &'a ModuleRowsNative,
}

unsafe extern "C" fn invalidate_name(state: *mut c_void, name: Name) {
    if !name.is_null() {
        // SAFETY: The cursor calls synchronously with a live file scope and binding name.
        unsafe {
            let state = &*state.cast::<WildcardBindings<'_>>();
            (state.native.bind)(state.context, name, unknown());
        }
    }
}

unsafe extern "C" fn invalidate_function(
    state: *mut c_void,
    _link: *const TypeRegistry,
    _ordinal: c_int,
    qualified: Name,
    name: Name,
    receiver: Name,
) {
    // SAFETY: The cursor lends the live registry names and binding state.
    unsafe {
        let bindings = &*state.cast::<WildcardBindings<'_>>();
        let name =
            mori_py_wildcard_binding(bindings.module, qualified, name, receiver);
        invalidate_name(state, name);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_invalidate_module_bindings(
    context: Context,
    registry: *const TypeRegistry,
    module: Name,
    native: &ModuleRowsNative,
    visit_scope: unsafe extern "C" fn(Context, *mut c_void, VisitName),
) {
    let mut state = WildcardBindings {
        context,
        module,
        native,
    };
    let state = ptr::from_mut(&mut state).cast();
    // SAFETY: Both cursors stay in the file and call synchronously before state goes out of scope.
    unsafe {
        visit_scope(context, state, invalidate_name);
        if !registry.is_null() && !module.is_null() {
            // Registry-only functions also need a shadow after the wildcard.
            let visits =
                (native.visit)(context, true, true, state, invalidate_function);
            (native.record)(true, visits);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_is_submodule(
    context: Context,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    qn: Name,
    has_prefix: unsafe extern "C" fn(Context, Name) -> bool,
) -> bool {
    if qn.is_null() {
        return false;
    }
    // SAFETY: The name, arena and registry are live throughout this lookup.
    unsafe {
        if cbm_registry_is_module(registry, qn) {
            return true;
        }
        let prefix = cbm_arena_sprintf(arena, c"%s.".as_ptr(), qn);
        !prefix.is_null() && has_prefix(context, prefix)
    }
}

#[repr(C)]
struct DefinitionBindings {
    contains: unsafe extern "C" fn(Context, Name) -> bool,
    class: unsafe extern "C" fn(Context, Name) -> Name,
    function: unsafe extern "C" fn(Context, Name) -> Name,
    bind: unsafe extern "C" fn(Context, Name, Type, Name),
    disable_proof: unsafe extern "C" fn(Context),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_bind_module_definition(
    context: Context,
    arena: *mut Arena,
    module: Name,
    expression: &ExpressionNative,
    native: &DefinitionBindings,
    node: &RawNode,
    class: bool,
) {
    if context.is_null() || module.is_null() || node.is_null() {
        return;
    }
    let expression = Expression::new(context, arena, expression);
    // SAFETY: The caller keeps the tree, context and registry alive.
    unsafe {
        let node = BorrowedNode::from_root(node);
        let name = node
            .field(c"name")
            .map_or(std::ptr::null_mut(), |name| expression.text(name));
        if name.is_null() || name.read() == 0 {
            (native.disable_proof)(context);
            return;
        }
        if !class && !(native.contains)(context, name) {
            return;
        }
        let qualified = expression.qualified(module, name);
        if qualified.is_null() {
            (native.disable_proof)(context);
            (native.bind)(context, name, unknown(), std::ptr::null());
            return;
        }
        if class {
            let class_name = (native.class)(context, qualified);
            let ty = if class_name.is_null() {
                unknown()
            } else {
                expression.make(Kind::NAMED, class_name, &[])
            };
            (native.bind)(context, name, ty, std::ptr::null());
        } else {
            let function = (native.function)(context, qualified);
            (native.bind)(context, name, unknown(), function);
        }
    }
}
