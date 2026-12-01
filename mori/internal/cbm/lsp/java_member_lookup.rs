//! Lookup through the Java registry's first superclass chain.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::null;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_type_registry::{
    RegisteredFunc, RegisteredType, TypeRegistry, cbm_registry_lookup_method,
    cbm_registry_lookup_method_by_args, cbm_registry_lookup_type,
};

#[repr(C)]
struct TypeMembers {
    field_names: *const *const c_char,
    field_types: *const Type,
    _super_qn: *const c_char,
    embedded: *const *const c_char,
}

impl TypeMembers {
    // The parent list is borrowed from the live native registry row.
    unsafe fn superclass(&self) -> *const c_char {
        if self.embedded.is_null() {
            null()
        } else {
            // SAFETY: The registry lends a null-terminated parent list.
            unsafe { *self.embedded }
        }
    }
}

unsafe extern "C" {
    fn cbm_java_type_members(row: *const RegisteredType) -> TypeMembers;
}

/// # Safety
///
/// The C caller lends the registry and non-null C strings for the call.
/// Registry field names are null-terminated and parallel to the types array.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_lookup_field_type(
    registry: *const TypeRegistry,
    mut class: *const c_char,
    name: *const c_char,
    max_hops: c_int,
) -> Type {
    // SAFETY: All rows and strings are borrowed from the caller's registry.
    unsafe {
        let name = CStr::from_ptr(name);
        for _ in 0..max_hops {
            if class.is_null() {
                break;
            }
            let row = cbm_registry_lookup_type(registry, class);
            if row.is_null() {
                break;
            }
            let members = cbm_java_type_members(row);
            if !members.field_names.is_null() && !members.field_types.is_null() {
                let mut index = 0;
                while !(*members.field_names.add(index)).is_null() {
                    let field = CStr::from_ptr(*members.field_names.add(index));
                    if field == name {
                        return *members.field_types.add(index);
                    }
                    index += 1;
                }
            }
            class = members.superclass();
        }
        cbm_type_unknown()
    }
}

/// # Safety
///
/// The C caller lends the registry and non-null C strings for the call.
/// The returned function is borrowed from the registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_lookup_method(
    registry: *const TypeRegistry,
    mut class: *const c_char,
    name: *const c_char,
    arg_count: c_int,
    max_hops: c_int,
) -> *const RegisteredFunc {
    // SAFETY: All rows and strings are borrowed from the caller's registry.
    unsafe {
        let mut fallback = null::<RegisteredFunc>();
        for _ in 0..max_hops {
            if class.is_null() {
                break;
            }
            let candidate = cbm_registry_lookup_method_by_args(
                registry, class, name, arg_count,
            );
            if !candidate.is_null() {
                return candidate;
            }
            if fallback.is_null() {
                fallback = cbm_registry_lookup_method(registry, class, name);
            }
            let row = cbm_registry_lookup_type(registry, class);
            if row.is_null() {
                break;
            }
            class = cbm_java_type_members(row).superclass();
        }
        fallback
    }
}
