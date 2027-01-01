//! Resolve Kotlin methods and properties through the native type registry.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_expression_nodes::kt_type_qn_of;
use crate::kotlin_names::{cbm_kotlin_function_name, cbm_kotlin_function_takes};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_type,
};
use crate::registry_overloads::{
    cbm_registry_fallback, cbm_registry_visit_overloads,
};

#[repr(C)]
pub(crate) struct TypeMembers {
    pub(crate) field_names: *const *const c_char,
    pub(crate) field_types: *const Type,
    method_names: *const *const c_char,
    pub(crate) embedded_types: *const *const c_char,
    pub(crate) alias_of: *const c_char,
    qualified: *const c_char,
    pub(crate) interface: bool,
}

unsafe extern "C" {
    fn cbm_registry_lookup_method_aliased(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
    pub(crate) fn cbm_kotlin_type_members(
        ty: *const RegisteredType,
    ) -> TypeMembers;
    fn cbm_kotlin_registered_func_qn(
        func: *const RegisteredFunc,
    ) -> *const c_char;
    fn cbm_kotlin_knows_arguments(row: *const RegisteredFunc) -> bool;
    fn cbm_kotlin_synth_method(
        arena: *mut c_void,
        receiver: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
    pub(crate) fn kt_join_dot(
        arena: *mut c_void,
        prefix: *const c_char,
        name: *const c_char,
    ) -> *const c_char;
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// The registry owns the null-terminated list and its strings.
unsafe fn names<'a>(
    mut cursor: *const *const c_char,
) -> impl Iterator<Item = &'a CStr> {
    std::iter::from_fn(move || {
        // SAFETY: The caller lends the list, including its terminator.
        unsafe {
            if cursor.is_null() || (*cursor).is_null() {
                return None;
            }
            let name = CStr::from_ptr(*cursor);
            cursor = cursor.add(1);
            Some(name)
        }
    })
}

/// # Safety
///
/// The caller lends the live registry and arena. Non-null names are C
/// strings. The returned method belongs to the registry or the arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_lookup_method(
    registry: *const TypeRegistry,
    arena: *mut c_void,
    class_qn: *const c_char,
    method_name: *const c_char,
) -> *const RegisteredFunc {
    if registry.is_null() || class_qn.is_null() || method_name.is_null() {
        return ptr::null();
    }

    const CAPACITY: usize = 32;
    let mut queue = [c""; CAPACITY];
    let mut visited = [c""; CAPACITY];
    let (mut head, mut tail, mut visited_count) = (0, 1, 0);

    // SAFETY: Calls borrow the registry, its rows, their strings, and the arena.
    unsafe {
        queue[0] = CStr::from_ptr(class_qn);
        let method = CStr::from_ptr(method_name);
        while head < tail {
            let current = queue[head];
            head += 1;
            if visited[..visited_count].contains(&current) {
                continue;
            }
            visited[visited_count] = current;
            visited_count += 1;

            let current_qn = current.as_ptr();
            let direct = cbm_registry_lookup_method_aliased(
                registry,
                current_qn,
                method_name,
            );
            if !direct.is_null() {
                if !is_member(direct, current) {
                    let member = cbm_registry_lookup_func(
                        registry,
                        kt_join_dot(arena, current_qn, method_name),
                    );
                    if !member.is_null() {
                        return member;
                    }
                }
                return direct;
            }

            let ty = cbm_registry_lookup_type(registry, current_qn);
            if ty.is_null() {
                continue;
            }
            let ty = cbm_kotlin_type_members(ty);
            if names(ty.method_names).any(|name| name == method) {
                return cbm_kotlin_synth_method(arena, current_qn, method_name);
            }

            if !ty.alias_of.is_null() && tail < CAPACITY {
                queue[tail] = CStr::from_ptr(ty.alias_of);
                tail += 1;
            }
            for base in names(ty.embedded_types).take(CAPACITY - tail) {
                queue[tail] = base;
                tail += 1;
            }
        }
    }
    ptr::null()
}

/// The nearest class or interface that all of these are or extend.
///
/// # Safety
///
/// The registry is live or null and owns the names of the result.
pub(crate) unsafe fn common_parent<'a>(
    registry: *const TypeRegistry,
    classes: &[&'a CStr],
) -> Option<&'a CStr> {
    let (&first, others) = classes.split_first()?;
    if others.iter().all(|&other| other == first) {
        return Some(first);
    }
    // SAFETY: The caller lends the registry.
    unsafe {
        let mut common = ancestors(registry, first);
        for other in others {
            let shared = ancestors(registry, other);
            common.retain(|class| shared.contains(class));
        }
        common.first().copied()
    }
}

struct ArgumentFit<'a> {
    class: &'a CStr,
    arguments: c_int,
    /// Skip an extension, and a method that could take one argument more.
    exact: bool,
    method: *const RegisteredFunc,
}

/// Whether the row is declared in this class. The row of an extension has the class as
/// its receiver too, but is named after the package.
unsafe fn is_member(row: *const RegisteredFunc, class: &CStr) -> bool {
    // SAFETY: The caller lends a live row, which owns its name.
    unsafe {
        let qualified = cbm_kotlin_registered_func_qn(row);
        !qualified.is_null()
            && CStr::from_ptr(qualified)
                .to_bytes()
                .strip_prefix(class.to_bytes())
                .is_some_and(|rest| rest.starts_with(b"."))
    }
}

unsafe extern "C" fn fit_overload(
    ctx: *mut c_void,
    _index: c_int,
    row: *const RegisteredFunc,
    _signature: Type,
    _min_params: c_int,
) -> bool {
    // SAFETY: The synchronous visitor lends the fit and a live row.
    unsafe {
        let fit = &mut *ctx.cast::<ArgumentFit<'_>>();
        if fit.method.is_null()
            && cbm_kotlin_knows_arguments(row)
            && cbm_kotlin_function_takes(row, fit.arguments)
            && !(fit.exact
                && (cbm_kotlin_function_takes(row, fit.arguments + 1)
                    || !is_member(row, fit.class)))
        {
            fit.method = row;
        }
        !fit.method.is_null()
    }
}

/// The method that takes this many arguments: the found one, or else an
/// overload in its class or in the parents of `owner`. Null if none does. A
/// method whose parameters are unknown takes any number. If the found one could
/// take more, an overload with exactly this many parameters comes first.
///
/// # Safety
///
/// The registry is live and owns the method, and the names are C strings.
pub(crate) unsafe fn overload_for(
    registry: *const TypeRegistry,
    owner: &CStr,
    name: &CStr,
    found: *const RegisteredFunc,
    arguments: c_int,
) -> *const RegisteredFunc {
    // SAFETY: The caller lends the registry and the method.
    unsafe {
        let takes = cbm_kotlin_function_takes(found, arguments);
        if takes
            && (!cbm_kotlin_knows_arguments(found)
                || !cbm_kotlin_function_takes(found, arguments + 1))
        {
            return found;
        }
        let mut fit = ArgumentFit {
            class: owner,
            arguments,
            exact: takes,
            method: ptr::null(),
        };
        let receiver = cbm_kotlin_function_name(found).receiver;
        let own = (!receiver.is_null()).then(|| CStr::from_ptr(receiver));
        for class in own.into_iter().chain(ancestors(registry, owner)) {
            fit.class = class;
            let mut layer = registry;
            while !layer.is_null() && fit.method.is_null() {
                cbm_registry_visit_overloads(
                    layer,
                    class.as_ptr(),
                    name.as_ptr(),
                    fit_overload,
                    (&raw mut fit).cast(),
                );
                layer = cbm_registry_fallback(layer);
            }
        }
        if fit.method.is_null() && takes {
            found
        } else {
            fit.method
        }
    }
}

/// The class that a `typealias` stands for, or the class itself.
///
/// # Safety
///
/// The registry is live or null and owns the name of the result.
pub(crate) unsafe fn unaliased(
    registry: *const TypeRegistry,
    mut class: &CStr,
) -> &CStr {
    // An alias can name another one, but valid code has no long chain.
    for _ in 0..8 {
        // SAFETY: The caller lends the registry for this lookup.
        unsafe {
            let row = cbm_registry_lookup_type(registry, class.as_ptr());
            if row.is_null() {
                break;
            }
            let alias = cbm_kotlin_type_members(row).alias_of;
            if alias.is_null() {
                break;
            }
            class = CStr::from_ptr(alias);
        }
    }
    class
}

/// A registered class and everything that it extends, the nearest first. The
/// class `Any` says nothing, so it is left out.
///
/// # Safety
///
/// The registry is live or null and owns the names of the result.
pub(crate) unsafe fn ancestors(
    registry: *const TypeRegistry,
    class: &CStr,
) -> Vec<&CStr> {
    let mut found = vec![class];
    let mut next = 0;
    // SAFETY: The caller lends the registry for this lookup.
    unsafe {
        while !registry.is_null() && next < found.len() {
            let row = cbm_registry_lookup_type(registry, found[next].as_ptr());
            next += 1;
            if row.is_null() {
                // Without its row, a class can still be named as a parent.
                continue;
            }
            for parent in names(cbm_kotlin_type_members(row).embedded_types) {
                let parent = unaliased(registry, parent);
                if parent != c"kotlin.Any" && !found.contains(&parent) {
                    found.push(parent);
                }
            }
        }
    }
    found
}

/// The type of a property of the class or of the nearest parent that has one. It can be
/// the unknown type.
///
/// # Safety
///
/// The registry is live and owns the type.
pub(crate) unsafe fn property_type(
    registry: *const TypeRegistry,
    class: &CStr,
    property: &CStr,
) -> Option<Type> {
    // SAFETY: The row is one of the list of types.
    unsafe {
        property_row(registry, class, property)
            .map(|(members, row)| *members.field_types.add(row))
    }
}

/// The members of the nearest class that has the property, and its place among them.
unsafe fn property_row(
    registry: *const TypeRegistry,
    class: &CStr,
    property: &CStr,
) -> Option<(TypeMembers, usize)> {
    // SAFETY: The registry owns the rows, whose lists of names and types are parallel.
    unsafe {
        ancestors(registry, class).into_iter().find_map(|class| {
            let row = cbm_registry_lookup_type(registry, class.as_ptr());
            if row.is_null() {
                return None;
            }
            let members = cbm_kotlin_type_members(row);
            let field =
                names(members.field_names).position(|name| name == property)?;
            (!members.field_types.is_null()).then_some((members, field))
        })
    }
}

/// The entry of a class that keeps the parameters of the function in a property. No property
/// has such a name.
///
/// # Safety
///
/// The arena is live, and the name is a C string.
pub(crate) unsafe fn parameters_name(
    arena: *mut Arena,
    property: *const c_char,
) -> *const c_char {
    // SAFETY: The caller lends the name, and the arena copies the text.
    unsafe {
        let name = [CStr::from_ptr(property).to_bytes(), b"()"].concat();
        cbm_arena_strndup(arena, name.as_ptr().cast(), name.len())
    }
}

/// What the function in a property takes, as `(Int,?)`. None if the property holds none or
/// if Mori does not know it.
///
/// # Safety
///
/// The registry is live and owns the text. The names are C strings.
pub(crate) unsafe fn function_parameters_of<'a>(
    registry: *const TypeRegistry,
    class: &CStr,
    property: &CStr,
) -> Option<&'a [u8]> {
    let entry = [property.to_bytes(), b"()\0"].concat();
    // SAFETY: The registry owns the rows, whose lists of names and types are parallel.
    unsafe {
        let (members, _) = property_row(registry, class, property)?;
        let row = names(members.field_names)
            .position(|name| name.to_bytes_with_nul() == entry)?;
        let text = kt_type_qn_of(*members.field_types.add(row));
        (!text.is_null()).then(|| CStr::from_ptr(text).to_bytes())
    }
}

/// # Safety
///
/// The caller lends the live registry. Non-null names are live C strings.
/// The returned type is static or borrowed from the registry.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_kotlin_lookup_property_type(
    registry: *const TypeRegistry,
    class_qn: *const c_char,
    prop_name: *const c_char,
) -> Type {
    if registry.is_null() || class_qn.is_null() || prop_name.is_null() {
        return unsafe { cbm_type_unknown() };
    }
    // SAFETY: The caller lends the registry and the names for this lookup.
    unsafe {
        let class = CStr::from_ptr(class_qn);
        let prop = CStr::from_ptr(prop_name);
        let mut root = Some(class);
        let mut pending = Vec::new();
        let mut visited = HashSet::new();
        while let Some(owner) = root.take().or_else(|| pending.pop()) {
            if visited.contains(owner) {
                continue;
            }
            let ty = cbm_registry_lookup_type(registry, owner.as_ptr());
            if ty.is_null() {
                continue;
            }
            let ty = cbm_kotlin_type_members(ty);
            if !ty.field_types.is_null()
                && let Some(row) =
                    names(ty.field_names).position(|name| name == prop)
            {
                let found = *ty.field_types.add(row);
                if owner == class || !cbm_type_is_unknown(found) {
                    return found;
                }
                continue;
            }
            let mut parents = names(ty.embedded_types).peekable();
            if parents.peek().is_some() {
                visited.insert(owner);
                // Pop the first declared parent first, preserving depth-first lookup.
                let first_parent = pending.len();
                pending.extend(parents);
                pending[first_parent..].reverse();
            }
        }
        cbm_type_unknown()
    }
}
