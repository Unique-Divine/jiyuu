//! Build Rust cross-file registry rows from ordered definitions and impl relations.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::offset_of;
use std::ptr::{null, null_mut};
use std::slice;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_func};
use crate::go_registry_defs::cbm_label_is_type_like;
use crate::lang_specs::lang;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strdup,
    cbm_registry_finalize,
};
use crate::php_registry_seed::cbm_type_materialize_signature_params;
use crate::rust_local_defs::{
    ABSTRACT, Routine, TRAIT_IMPL, cbm_rust_local_add_routine,
    cbm_rust_local_add_type, cbm_rust_local_type_count, parse_parameter,
};
use crate::rust_local_refine::cbm_rust_refine_type_at;
use crate::rust_registry_traits::{
    TraitIndex, cbm_rust_build_trait_name_index, cbm_rust_canonical_impl_trait,
    cbm_rust_registered_type_add_embedded, cbm_rust_trait_index_get,
    cbm_rust_trait_index_put, cbm_rust_trait_registry_row,
};
use crate::rust_type_parse::cbm_rust_parse_type_text;

type Name = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Definition {
    qualified: Name,
    name: Name,
    label: Name,
    receiver: Name,
    module: Name,
    returns: Name,
    _embedded: Name,
    _fields: Name,
    _methods: Name,
    signature_text: *const Name,
    signature_count: c_int,
    trait_name: Name,
    is_interface: bool,
    is_relation: bool,
    is_abstract: bool,
}

// `rust_lsp.c` checks the same numbers for CBMRustLSPDef.
const _: () = assert!(
    size_of::<usize>() != 8
        || (size_of::<Definition>() == 104
            && offset_of!(Definition, signature_count) == 80
            && offset_of!(Definition, trait_name) == 88
            && offset_of!(Definition, is_abstract) == 98)
);

#[repr(C)]
struct Registry {
    arena: *mut Arena,
    native: *mut TypeRegistry,
    module: Name,
    types: *mut c_void,
    traits: *mut TraitIndex,
}

unsafe extern "C" {
    fn cbm_rust_cross_alloc_registry(arena: *mut Arena) -> *mut TypeRegistry;
    fn cbm_rust_cross_definition_language(
        records: *const c_void,
        index: c_int,
    ) -> c_int;
    fn cbm_rust_cross_project_def(
        records: *const c_void,
        index: c_int,
        out: *mut Definition,
    );
    pub(super) fn cbm_rust_cross_populate(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
        definitions: *const Definition,
        count: c_int,
        module: Name,
    );
    fn cbm_rust_cross_seal(registry: *mut TypeRegistry);
}

impl Registry {
    /// # Safety
    /// The name and borrowed type index must stay live through the lookup.
    unsafe fn register_type(
        &self,
        qualified: Name,
        name: Name,
        interface: bool,
    ) -> c_int {
        // SAFETY: The registry borrows the arena-owned names for this registration.
        unsafe {
            cbm_rust_local_add_type(self.native, qualified, name, interface);
            let row = cbm_rust_local_type_count(self.native) - 1;
            cbm_rust_trait_index_put(self.types, self.arena, qualified, row);
            row
        }
    }

    /// # Safety
    /// The original receiver name is live and its copy belongs to this arena.
    unsafe fn receiver(&self, qualified: Name, copy: Name) -> c_int {
        // SAFETY: The index and native strings are borrowed from this registry.
        unsafe {
            let row = cbm_rust_trait_index_get(self.types, qualified);
            if row >= 0 {
                return row;
            }
            let name = CStr::from_ptr(qualified)
                .to_bytes()
                .iter()
                .rposition(|&byte| byte == b'.')
                .map_or(copy, |dot| {
                    cbm_arena_strdup(self.arena, qualified.add(dot + 1))
                        .cast_const()
                });
            self.register_type(copy, name, false)
        }
    }

    /// # Safety
    /// The textual return list and module belong to the current registry build.
    unsafe fn returns(&self, text: Name, module: Name) -> *const Type {
        if text.is_null() {
            return null();
        }
        // SAFETY: The copy and its parsed type vector stay live in the current arena.
        unsafe {
            let bytes = CStr::from_ptr(text).to_bytes();
            if bytes.is_empty() {
                return null();
            }
            let count = bytes.iter().filter(|&&byte| byte == b'|').count() + 1;
            let Some(size) = (count + 1).checked_mul(size_of::<Type>()) else {
                return null();
            };
            let list = cbm_arena_alloc(self.arena, size).cast::<Type>();
            let copy = cbm_arena_strdup(self.arena, text);
            if list.is_null() || copy.is_null() {
                return null();
            }
            let mut start = 0;
            let mut index = 0;
            for end in bytes
                .iter()
                .enumerate()
                .filter_map(|(index, &byte)| (byte == b'|').then_some(index))
                .chain(std::iter::once(bytes.len()))
            {
                ffi_output::write(copy.add(end), 0);
                if end > start {
                    let ty = cbm_rust_parse_type_text(
                        self.arena.cast(),
                        copy.add(start),
                        module,
                        null(),
                    );
                    ffi_output::write(list.add(index), ty);
                    index += 1;
                }
                start = end + 1;
            }
            ffi_output::write(list.add(index), null());
            list
        }
    }

    /// # Safety
    /// The definition and its trait index belong to the current build.
    unsafe fn routine(
        &self,
        def: &Definition,
        traits: &TraitIndex,
        method: bool,
    ) {
        // SAFETY: All registrations and parsed types borrow the current registry arena.
        unsafe {
            let qualified = cbm_arena_strdup(self.arena, def.qualified);
            let name = cbm_arena_strdup(self.arena, def.name);
            let mut module = if def.module.is_null() {
                self.module
            } else {
                def.module
            };
            let mut flags = if def.is_abstract { ABSTRACT } else { 0 };
            let mut trait_name = null();
            if !def.trait_name.is_null() && *def.trait_name != 0 {
                flags |= TRAIT_IMPL;
                trait_name = cbm_rust_canonical_impl_trait(
                    self.arena,
                    traits,
                    def.trait_name,
                    module,
                );
            }
            let returns = self.returns(def.returns, module);
            let params = cbm_type_materialize_signature_params(
                self.arena,
                def.signature_text,
                def.signature_count,
                parse_parameter,
                std::ptr::from_mut(&mut module).cast(),
            );
            let signature =
                cbm_type_func(self.arena.cast(), null(), params, returns);
            let mut receiver = null();
            if method && !def.receiver.is_null() && *def.receiver != 0 {
                receiver = cbm_arena_strdup(self.arena, def.receiver);
                self.receiver(def.receiver, receiver);
            }
            let routine = Routine {
                qualified,
                name,
                receiver,
                signature,
                trait_name,
                flags,
            };
            ffi_output::written(&routine, 1);
            cbm_rust_local_add_routine(self.native, &routine);
            if !receiver.is_null() && !trait_name.is_null() {
                let row = cbm_rust_trait_index_get(self.types, receiver);
                if row >= 0 {
                    cbm_rust_registered_type_add_embedded(
                        self.arena,
                        cbm_rust_refine_type_at(self.native, row),
                        trait_name,
                    );
                }
            }
        }
    }
}

/// # Safety
/// C lends its initialized registry, build memos, and contiguous definition array.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_populate_cross_defs(
    registry: &Registry,
    defs: *const Definition,
    count: c_int,
) {
    // SAFETY: The extracted definitions and registry arena remain live for all passes.
    unsafe {
        let defs = if count > 0 {
            slice::from_raw_parts(defs, count as usize)
        } else {
            &[]
        };
        for index in 0..cbm_rust_local_type_count(registry.native) {
            let row = cbm_rust_trait_registry_row(registry.native, index);
            if !row.name.is_null() {
                cbm_rust_trait_index_put(
                    registry.types,
                    registry.arena,
                    row.name,
                    index,
                );
            }
        }
        for def in defs {
            if def.qualified.is_null()
                || def.name.is_null()
                || def.label.is_null()
                || !cbm_label_is_type_like(def.label)
            {
                continue;
            }
            let label = CStr::from_ptr(def.label).to_bytes();
            registry.register_type(
                cbm_arena_strdup(registry.arena, def.qualified),
                cbm_arena_strdup(registry.arena, def.name),
                def.is_interface || matches!(label, b"Trait" | b"Interface"),
            );
        }
        let traits = &mut *registry.traits;
        traits.count = cbm_rust_local_type_count(registry.native);
        cbm_rust_build_trait_name_index(registry.arena, traits);
        for def in defs.iter().filter(|def| {
            def.is_relation
                && !def.receiver.is_null()
                && !def.trait_name.is_null()
        }) {
            let module = if def.module.is_null() {
                registry.module
            } else {
                def.module
            };
            let trait_name = cbm_rust_canonical_impl_trait(
                registry.arena,
                traits,
                def.trait_name,
                module,
            );
            if !trait_name.is_null() {
                let mut row =
                    cbm_rust_trait_index_get(registry.types, def.receiver);
                if row < 0 {
                    let copy = cbm_arena_strdup(registry.arena, def.receiver);
                    row = registry.receiver(def.receiver, copy);
                }
                if row >= 0 {
                    cbm_rust_registered_type_add_embedded(
                        registry.arena,
                        cbm_rust_refine_type_at(registry.native, row),
                        trait_name,
                    );
                }
            }
        }
        for def in defs {
            if def.is_relation
                || def.qualified.is_null()
                || def.name.is_null()
                || def.label.is_null()
            {
                continue;
            }
            match CStr::from_ptr(def.label).to_bytes() {
                b"Function" => registry.routine(def, traits, false),
                b"Method" => registry.routine(def, traits, true),
                _ => {}
            }
        }
        cbm_registry_finalize(registry.native);
    }
}

/// # Safety
/// The caller lends a live arena and a mixed-language definition array.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_build_shared_registry(
    arena: *mut Arena,
    records: *const c_void,
    count: c_int,
) -> *mut TypeRegistry {
    if arena.is_null() {
        return null_mut();
    }
    // SAFETY: The projection writes one initialized Rust row for each selected definition.
    unsafe {
        let registry = cbm_rust_cross_alloc_registry(arena);
        if registry.is_null() {
            return null_mut();
        }
        let mut definitions = null_mut::<Definition>();
        let mut rust_count = 0;
        if count > 0 {
            let Some(bytes) =
                (count as usize).checked_mul(size_of::<Definition>())
            else {
                return null_mut();
            };
            definitions = cbm_arena_alloc(arena, bytes).cast();
            if definitions.is_null() {
                return null_mut();
            }
            for index in 0..count {
                if cbm_rust_cross_definition_language(records, index)
                    == lang::RUST
                {
                    cbm_rust_cross_project_def(
                        records,
                        index,
                        definitions.add(rust_count),
                    );
                    rust_count += 1;
                }
            }
        }
        let definitions = if rust_count == 0 { null() } else { definitions };
        cbm_rust_cross_populate(
            registry,
            arena,
            definitions,
            rust_count as c_int,
            null(),
        );
        cbm_rust_cross_seal(registry);
        registry
    }
}
