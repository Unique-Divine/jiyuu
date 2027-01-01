//! Find the companion object of a Kotlin class.
//!
//! Each class with a companion has a type `<class>.Companion`. A companion with a name
//! of its own, `companion object Factory`, is the parent of that type, so its members
//! are found through it.

use std::ffi::{CStr, c_void};

use crate::kotlin_member_lookup::{
    ancestors, cbm_kotlin_type_members, kt_join_dot,
};
use crate::native_type_registry::{
    TypeRegistry, cbm_arena_strndup, cbm_registry_lookup_type,
};

type Name = *const std::ffi::c_char;

const COMPANION: &CStr = c"Companion";

/// The name `<class>.Companion` for the companion `qualified`, or `None` if the
/// companion has that name itself.
///
/// # Safety
///
/// The arena is live and `qualified` is a C string.
pub(crate) unsafe fn companion_alias(
    arena: *mut c_void,
    qualified: Name,
) -> Option<Name> {
    // SAFETY: The caller lends the arena and the name.
    unsafe {
        let bytes = CStr::from_ptr(qualified).to_bytes();
        let dot = bytes.iter().rposition(|&byte| byte == b'.')?;
        if &bytes[dot + 1..] == COMPANION.to_bytes() {
            return None;
        }
        let class = cbm_arena_strndup(arena.cast(), qualified, dot);
        Some(kt_join_dot(arena, class, COMPANION.as_ptr()))
    }
}

/// The companion of a class, or `None` if the class has none that Mori knows.
///
/// # Safety
///
/// The arena and the registry are live. A non-null class is a C string.
pub(crate) unsafe fn companion(
    arena: *mut c_void,
    registry: *const TypeRegistry,
    class: Name,
) -> Option<Name> {
    if class.is_null() || registry.is_null() {
        return None;
    }
    // SAFETY: The caller lends the arena, the registry and the name.
    unsafe {
        let name = kt_join_dot(arena, class, COMPANION.as_ptr());
        (!cbm_registry_lookup_type(registry, name).is_null()).then_some(name)
    }
}

/// The companions whose members a call in the class sees without a receiver: its own,
/// and those of its superclasses. The companion of an interface is not among them.
///
/// # Safety
///
/// The arena and the registry are live. A non-null class is a C string.
pub(crate) unsafe fn visible_companions(
    arena: *mut c_void,
    registry: *const TypeRegistry,
    class: Name,
) -> Vec<Name> {
    if class.is_null() || registry.is_null() {
        return Vec::new();
    }
    // SAFETY: The caller lends the arena, the registry and the name.
    unsafe {
        let own = CStr::from_ptr(class);
        ancestors(registry, own)
            .into_iter()
            .filter(|&parent| {
                let row = cbm_registry_lookup_type(registry, parent.as_ptr());
                parent == own
                    || !row.is_null() && !cbm_kotlin_type_members(row).interface
            })
            .filter_map(|parent| companion(arena, registry, parent.as_ptr()))
            .collect()
    }
}
