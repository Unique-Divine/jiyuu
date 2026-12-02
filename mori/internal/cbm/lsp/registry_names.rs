//! Resolve registry names across native storage layers.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::native_type_registry::{
    RegisteredFunc, RegisteredType, TypeRegistry,
};
use crate::registry_overloads::{cbm_registry_fallback, symbol_qn};

const ALIAS_LIMIT: usize = 16;

unsafe extern "C" {
    pub(crate) fn cbm_registry_local_type(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> *const RegisteredType;
    pub(crate) fn cbm_registry_local_func(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> *const RegisteredFunc;
    fn cbm_registry_overlay_copy_func(
        head: *mut TypeRegistry,
        source: *const RegisteredFunc,
    ) -> *mut RegisteredFunc;
    fn cbm_registry_overlay_copy_type(
        head: *mut TypeRegistry,
        source: *const RegisteredType,
    ) -> *mut RegisteredType;
    fn cbm_registry_local_method(
        registry: *const TypeRegistry,
        receiver: *const c_char,
        name: *const c_char,
    ) -> *const RegisteredFunc;
    fn cbm_registry_type_alias(row: *const RegisteredType) -> *const c_char;
    fn cbm_registry_local_module(
        registry: *const TypeRegistry,
        qn: *const c_char,
    ) -> bool;
    fn cbm_registry_local_export(
        registry: *const TypeRegistry,
        module: *const c_char,
        name: *const c_char,
        target: *mut *const c_char,
    ) -> bool;
}

fn non_null<T>(row: *const T) -> Option<*const T> {
    (!row.is_null()).then_some(row)
}

unsafe fn first_layer<T>(
    mut registry: *const TypeRegistry,
    mut lookup: impl FnMut(*const TypeRegistry) -> Option<T>,
) -> Option<T> {
    while !registry.is_null() {
        if let Some(found) = lookup(registry) {
            return Some(found);
        }
        // SAFETY: The caller lends the registry and its fallback chain.
        registry = unsafe { cbm_registry_fallback(registry) };
    }
    None
}

unsafe fn for_update<Row>(
    head: *mut TypeRegistry,
    qn: *const c_char,
    lookup: unsafe extern "C" fn(
        *const TypeRegistry,
        *const c_char,
    ) -> *const Row,
    copy: unsafe extern "C" fn(*mut TypeRegistry, *const Row) -> *mut Row,
) -> *mut Row {
    // SAFETY: C lends the writable head, its fallback chain and the lookup key.
    let selected = unsafe {
        first_layer(head, |layer| {
            non_null(lookup(layer, qn)).map(|row| (layer, row))
        })
    };
    match selected {
        Some((layer, row)) if ptr::eq(layer, head) => row.cast_mut(),
        // SAFETY: The selected row belongs to a live fallback, separate from head.
        Some((_, row)) => unsafe { copy(head, row) },
        None => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_func_for_update(
    head: *mut TypeRegistry,
    qn: *const c_char,
) -> *mut RegisteredFunc {
    // SAFETY: The C entry point checked that the head is writable and the key is present.
    unsafe {
        for_update(
            head,
            qn,
            cbm_registry_local_func,
            cbm_registry_overlay_copy_func,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_registry_rust_type_for_update(
    head: *mut TypeRegistry,
    qn: *const c_char,
) -> *mut RegisteredType {
    // SAFETY: The C entry point checked that the head is writable and the key is present.
    unsafe {
        for_update(
            head,
            qn,
            cbm_registry_local_type,
            cbm_registry_overlay_copy_type,
        )
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_lookup_type(
    registry: *const TypeRegistry,
    qn: *const c_char,
) -> *const RegisteredType {
    if qn.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the registry and the complete lookup key.
    unsafe {
        first_layer(registry, |layer| {
            non_null(cbm_registry_local_type(layer, qn))
        })
    }
    .unwrap_or(ptr::null())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_lookup_func(
    registry: *const TypeRegistry,
    qn: *const c_char,
) -> *const RegisteredFunc {
    if qn.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the registry and the complete lookup key.
    unsafe {
        first_layer(registry, |layer| {
            non_null(cbm_registry_local_func(layer, qn))
        })
    }
    .unwrap_or(ptr::null())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_lookup_method(
    registry: *const TypeRegistry,
    receiver: *const c_char,
    name: *const c_char,
) -> *const RegisteredFunc {
    if receiver.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the registry and both complete lookup keys.
    unsafe {
        first_layer(registry, |layer| {
            non_null(cbm_registry_local_method(layer, receiver, name))
        })
    }
    .unwrap_or(ptr::null())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_lookup_symbol(
    registry: *const TypeRegistry,
    package: *const c_char,
    name: *const c_char,
) -> *const RegisteredFunc {
    if registry.is_null() || package.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: The caller lends the registry and both complete lookup keys.
    unsafe {
        let mut buf = [0; 512];
        let Some(qn) =
            symbol_qn(CStr::from_ptr(package), CStr::from_ptr(name), &mut buf)
        else {
            return ptr::null();
        };
        cbm_registry_rust_lookup_func(registry, qn.as_ptr())
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_resolve_alias(
    registry: *const TypeRegistry,
    qn: *const c_char,
) -> *const RegisteredType {
    // SAFETY: The registry lends the returned rows and their alias names.
    unsafe {
        let mut row = cbm_registry_rust_lookup_type(registry, qn);
        for _ in 0..ALIAS_LIMIT {
            if row.is_null() {
                break;
            }
            let next = cbm_registry_rust_lookup_type(
                registry,
                cbm_registry_type_alias(row),
            );
            if next.is_null() {
                break;
            }
            row = next;
        }
        row
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_lookup_method_aliased(
    registry: *const TypeRegistry,
    receiver: *const c_char,
    name: *const c_char,
) -> *const RegisteredFunc {
    if registry.is_null() || receiver.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: The registry lends each alias name for use as the next key.
    unsafe {
        let method = cbm_registry_rust_lookup_method(registry, receiver, name);
        if !method.is_null() {
            return method;
        }
        let mut row = cbm_registry_rust_lookup_type(registry, receiver);
        for _ in 0..ALIAS_LIMIT {
            if row.is_null() {
                break;
            }
            let alias = cbm_registry_type_alias(row);
            if alias.is_null() {
                break;
            }
            let method = cbm_registry_rust_lookup_method(registry, alias, name);
            if !method.is_null() {
                return method;
            }
            row = cbm_registry_rust_lookup_type(registry, alias);
        }
    }
    ptr::null()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_is_module(
    registry: *const TypeRegistry,
    qn: *const c_char,
) -> bool {
    if qn.is_null() {
        return false;
    }
    // SAFETY: The caller lends the registry and the complete lookup key.
    unsafe {
        first_layer(registry, |layer| {
            cbm_registry_local_module(layer, qn).then_some(())
        })
    }
    .is_some()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_registry_rust_lookup_export(
    registry: *const TypeRegistry,
    module: *const c_char,
    name: *const c_char,
) -> *const c_char {
    if module.is_null() || name.is_null() {
        return ptr::null();
    }
    // SAFETY: C borrows target for the duration of this lookup and writes it
    // when the export exists. A present null target still masks fallback.
    unsafe {
        first_layer(registry, |layer| {
            let mut target = ptr::null();
            cbm_registry_local_export(layer, module, name, &raw mut target)
                .then_some(target)
        })
    }
    .unwrap_or(ptr::null())
}
