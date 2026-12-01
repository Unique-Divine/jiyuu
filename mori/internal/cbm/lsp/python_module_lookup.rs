//! Resolve Python module members and exported import targets.

use std::ffi::{CStr, c_char};
use std::ptr;

use crate::{
    ffi_output,
    native_type_registry::{
        Arena, RegisteredFunc, RegisteredType, TypeRegistry,
        cbm_registry_lookup_func, cbm_registry_lookup_symbol,
        cbm_registry_lookup_type,
    },
    node_helpers::cbm_arena_strndup,
};

type Name = *const c_char;
type Qualify = unsafe extern "C" fn(*mut Arena, Name, Name) -> Name;
type QualifyPrefix = unsafe extern "C" fn(*mut Arena, Name, usize, Name) -> Name;

unsafe extern "C" {
    pub(super) fn cbm_fqn_symbol_scope_len(module: Name) -> usize;
    fn cbm_registry_lookup_export(
        registry: *const TypeRegistry,
        scope: Name,
        name: Name,
    ) -> Name;
    pub(super) fn cbm_registry_is_module(
        registry: *const TypeRegistry,
        module: Name,
    ) -> bool;
}

#[repr(C)]
struct Member {
    function: *const RegisteredFunc,
    class: *const RegisteredType,
}

impl Member {
    const NONE: Self = Self {
        function: ptr::null(),
        class: ptr::null(),
    };

    fn found(&self) -> bool {
        !self.function.is_null() || !self.class.is_null()
    }
}

struct Lookup {
    arena: *mut Arena,
    registry: *const TypeRegistry,
    qualify: Qualify,
}

impl Lookup {
    unsafe fn exact(&self, module: Name, name: Name) -> Member {
        // SAFETY: The native file lends these registry entries, names and arena.
        unsafe {
            let function =
                cbm_registry_lookup_symbol(self.registry, module, name);
            if !function.is_null() {
                return Member {
                    function,
                    ..Member::NONE
                };
            }
            let qn = (self.qualify)(self.arena, module, name);
            if !qn.is_null() {
                let class = cbm_registry_lookup_type(self.registry, qn);
                if !class.is_null() {
                    return Member {
                        class,
                        ..Member::NONE
                    };
                }
            }
            // Package exports are keyed by symbol scope without the file leaf.
            let extent = cbm_fqn_symbol_scope_len(module);
            let scope = if module.add(extent).read() != 0 {
                cbm_arena_strndup(self.arena.cast(), module, extent)
            } else {
                module
            };
            if scope.is_null() {
                return Member::NONE;
            }
            let target = cbm_registry_lookup_export(self.registry, scope, name);
            if target.is_null() {
                return Member::NONE;
            }
            let function = cbm_registry_lookup_func(self.registry, target);
            let class = if function.is_null() {
                cbm_registry_lookup_type(self.registry, target)
            } else {
                ptr::null()
            };
            Member { function, class }
        }
    }

    unsafe fn with_prefix(
        &self,
        file: Name,
        module: &CStr,
        end: usize,
        name: Name,
        qualify_prefix: QualifyPrefix,
    ) -> Member {
        // SAFETY: The caller supplies a live file spelling and an in-range prefix boundary.
        unsafe {
            let prefix = &CStr::from_ptr(file).to_bytes()[..end];
            if prefix.is_empty()
                || module
                    .to_bytes()
                    .strip_prefix(prefix)
                    .is_some_and(|tail| tail.starts_with(b"."))
            {
                return Member::NONE;
            }
            let qualified =
                qualify_prefix(self.arena, file, end, module.as_ptr());
            if qualified.is_null() {
                Member::NONE
            } else {
                self.exact(qualified, name)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_module_member(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    file: Name,
    module: Name,
    name: Name,
    qualify: Qualify,
    qualify_prefix: QualifyPrefix,
) -> Member {
    if registry.is_null() || module.is_null() || name.is_null() {
        return Member::NONE;
    }
    let lookup = Lookup {
        arena,
        registry,
        qualify,
    };
    // SAFETY: C lends the source module and member names for the duration of the lookup.
    unsafe {
        let exact = lookup.exact(module, name);
        if exact.found() || file.is_null() {
            return exact;
        }
        let file_bytes = CStr::from_ptr(file).to_bytes();
        let module = CStr::from_ptr(module);
        // After the source spelling, probe the importing package, then the project root.
        let last = file_bytes.iter().rposition(|&byte| byte == b'.');
        let first = file_bytes.iter().position(|&byte| byte == b'.');
        if let Some(end) = last
            && end > 0
        {
            let member =
                lookup.with_prefix(file, module, end, name, qualify_prefix);
            if member.found() {
                return member;
            }
        }
        match first {
            Some(end) if first != last => {
                lookup.with_prefix(file, module, end, name, qualify_prefix)
            }
            _ => Member::NONE,
        }
    }
}

#[repr(C)]
pub(super) struct CanonicalImport {
    pub(super) target: Name,
    pub(super) module: bool,
}

impl CanonicalImport {
    const KEEP: Self = Self {
        target: ptr::null(),
        module: false,
    };
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn mori_py_canonical_import(
    arena: *mut Arena,
    registry: *const TypeRegistry,
    qn: Name,
) -> CanonicalImport {
    if registry.is_null() || qn.is_null() {
        return CanonicalImport::KEEP;
    }
    // SAFETY: The arena outlives all retained import names. The registry retains the export target.
    unsafe {
        if !cbm_registry_lookup_type(registry, qn).is_null()
            || !cbm_registry_lookup_func(registry, qn).is_null()
        {
            return CanonicalImport::KEEP;
        }
        let bytes = CStr::from_ptr(qn).to_bytes();
        if let Some(dot) = bytes.iter().rposition(|&byte| byte == b'.')
            && dot > 0
        {
            let module = cbm_arena_strndup(arena.cast(), qn, dot);
            if !module.is_null() {
                let scope = cbm_fqn_symbol_scope_len(module);
                ffi_output::write(module.add(scope), 0);
                let target = cbm_registry_lookup_export(
                    registry,
                    module,
                    qn.add(dot + 1),
                );
                if !target.is_null() {
                    return CanonicalImport {
                        target,
                        module: false,
                    };
                }
            }
        }
        CanonicalImport {
            target: ptr::null(),
            module: cbm_registry_is_module(registry, qn),
        }
    }
}
