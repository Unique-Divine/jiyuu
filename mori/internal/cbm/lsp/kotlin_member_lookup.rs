//! Resolve Kotlin methods and properties through the native type registry.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_type_registry::{
    RegisteredFunc, RegisteredType, TypeRegistry, cbm_registry_lookup_func,
    cbm_registry_lookup_type,
};

#[repr(C)]
pub(crate) struct TypeMembers {
    pub(crate) field_names: *const *const c_char,
    pub(crate) field_types: *const Type,
    method_names: *const *const c_char,
    pub(crate) embedded_types: *const *const c_char,
    pub(crate) alias_of: *const c_char,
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
                let qn = cbm_kotlin_registered_func_qn(direct);
                let is_member = !qn.is_null()
                    && CStr::from_ptr(qn)
                        .to_bytes()
                        .strip_prefix(current.to_bytes())
                        .is_some_and(|suffix| suffix.starts_with(b"."));
                if !is_member {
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
