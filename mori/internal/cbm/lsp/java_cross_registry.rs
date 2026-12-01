//! Build and seal the shared Java and Kotlin registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{copy_nonoverlapping, null_mut};

use crate::java_cross_defs::cbm_java_register_cross_defs;
use crate::java_cross_file::cbm_java_stdlib_register;
use crate::java_type_node::cbm_ffi_mark_written;
use crate::lang_specs::lang;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_registry_finalize_into,
};

#[repr(C)]
struct DefinitionKind {
    label: *const c_char,
    _jvm: bool,
    language: c_int,
}

unsafe extern "C" {
    fn cbm_java_new_cross_registry(arena: *mut Arena) -> *mut TypeRegistry;
    fn cbm_java_cross_def_kind(
        defs: *const c_void,
        index: c_int,
    ) -> DefinitionKind;
    fn cbm_java_seal_cross_registry(
        arena: *mut Arena,
        registry: *mut TypeRegistry,
    );
}

/// # Safety
///
/// C lends a live arena or NULL and an array of `count` native definition
/// rows of size `stride`. The rows' strings outlive the resulting registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_java_build_cross_registry_rust(
    arena: *mut Arena,
    defs: *const c_void,
    count: c_int,
    stride: usize,
) -> *mut TypeRegistry {
    // SAFETY: The native functions initialize and index the arena-owned
    // registry. The partition copies non-overlapping native rows in range.
    unsafe {
        let registry = cbm_java_new_cross_registry(arena);
        if registry.is_null() {
            return null_mut();
        }
        cbm_java_stdlib_register(registry, arena);

        let capacity = count.max(0) as usize;
        let Some(bytes) = capacity.checked_mul(stride) else {
            return null_mut();
        };
        let rows = if bytes == 0 {
            null_mut()
        } else {
            let rows = cbm_arena_alloc(arena, bytes).cast::<u8>();
            if rows.is_null() {
                return null_mut();
            }
            rows
        };

        // Stable partition keeps the first match for overload ties.
        let mut total = 0;
        let mut type_count = 0;
        for types in [true, false] {
            for index in 0..count {
                let kind = cbm_java_cross_def_kind(defs, index);
                if !matches!(kind.language, lang::JAVA | lang::KOTLIN) {
                    continue;
                }
                let is_type = !kind.label.is_null()
                    && matches!(
                        CStr::from_ptr(kind.label).to_bytes(),
                        b"Class" | b"Interface" | b"Enum" | b"Type"
                    );
                if is_type == types {
                    copy_nonoverlapping(
                        defs.cast::<u8>().add(index as usize * stride),
                        rows.add(total * stride),
                        stride,
                    );
                    total += 1;
                }
            }
            if types {
                type_count = total;
            }
        }
        if total != 0 {
            cbm_ffi_mark_written(rows.cast(), total * stride);
        }

        // Signature lookups can see every type through the first index.
        cbm_java_register_cross_defs(
            arena,
            registry,
            rows.cast(),
            type_count as c_int,
        );
        cbm_registry_finalize_into(registry, arena);
        if total > type_count {
            cbm_java_register_cross_defs(
                arena,
                registry,
                rows.add(type_count * stride).cast(),
                (total - type_count) as c_int,
            );
        }
        cbm_registry_finalize_into(registry, arena);
        cbm_java_seal_cross_registry(arena, registry);
        registry
    }
}
