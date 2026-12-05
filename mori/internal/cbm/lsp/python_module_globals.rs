//! Bind Python module definitions and select registry entries visible in the module.

use std::ffi::{CStr, c_char, c_void};

use crate::ffi_output;
use crate::go_eval::native::Type;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_lookup_func,
};
use crate::python_expression::{
    Expression, Kind, Native as ExpressionNative, unknown,
};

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
