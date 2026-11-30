//! Register Rust types and signatures from the extractor's definition rows.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_func};
use crate::go_registry_defs::cbm_label_is_type_like;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strdup,
};
use crate::php_registry_seed::cbm_type_materialize_signature_params;
use crate::rust_registry_traits::{
    TraitIndex, cbm_rust_build_trait_name_index, cbm_rust_canonical_impl_trait,
    cbm_rust_trait_index_get, cbm_rust_trait_index_put,
    cbm_rust_trait_registry_row,
};
use crate::rust_type_parse::cbm_rust_parse_type_text;

type Name = *const c_char;
type Names = *const Name;

pub(super) const ABSTRACT: c_uint = 1 << 9;
pub(super) const TRAIT_IMPL: c_uint = 1 << 8;

#[repr(C)]
pub(super) struct Definition {
    pub(super) qualified_name: Name,
    pub(super) name: Name,
    pub(super) label: Name,
    receiver: Name,
    impl_trait: Name,
    return_type: Name,
    return_types: Names,
    param_names: Names,
    param_types: Names,
    signature_text: Names,
    signature_count: c_int,
    is_abstract: bool,
    pub(super) decorators: Names,
}

#[repr(C)]
pub(super) struct FileDefs {
    pub(super) arena: *mut Arena,
    pub(super) registry: *mut TypeRegistry,
    pub(super) result: *const c_void,
    pub(super) count: c_int,
    module: Name,
    pub(super) type_index: *mut c_void,
    trait_index: *mut TraitIndex,
}

#[repr(C)]
pub(super) struct Routine {
    pub(super) qualified: Name,
    pub(super) name: Name,
    pub(super) receiver: Name,
    pub(super) signature: Type,
    pub(super) trait_name: Name,
    pub(super) flags: c_uint,
}

unsafe extern "C" {
    pub(super) fn cbm_rust_local_type_count(
        registry: *const TypeRegistry,
    ) -> c_int;
    pub(super) fn cbm_rust_local_def(
        result: *const c_void,
        index: c_int,
    ) -> Definition;
    pub(super) fn cbm_rust_local_add_type(
        registry: *mut TypeRegistry,
        qualified: Name,
        short: Name,
        interface: bool,
    );
    pub(super) fn cbm_rust_local_add_routine(
        registry: *mut TypeRegistry,
        routine: &Routine,
    );
}

/// # Safety
/// The module pointer and all type text must be live terminated strings.
pub(super) unsafe extern "C" fn parse_parameter(
    arena: *mut Arena,
    text: Name,
    data: *mut c_void,
) -> Type {
    // SAFETY: The materializer borrows this module name for the whole parse.
    unsafe {
        cbm_rust_parse_type_text(
            arena.cast(),
            text,
            *data.cast::<Name>(),
            null(),
        )
    }
}

impl FileDefs {
    /// # Safety
    /// All input texts and their arena must stay live through parsing.
    unsafe fn parsed_types(&self, names: Names, fallback: Name) -> *const Type {
        // SAFETY: A non-null list is terminated by the extractor.
        unsafe {
            let mut count = 0;
            if names.is_null() {
                count = usize::from(!fallback.is_null() && *fallback != 0);
            } else {
                while !(*names.add(count)).is_null() {
                    count += 1;
                }
            }
            if count == 0 {
                return null();
            }
            let Some(bytes) = (count + 1).checked_mul(size_of::<Type>()) else {
                return null();
            };
            let types = cbm_arena_alloc(self.arena, bytes).cast::<Type>();
            if types.is_null() {
                return null();
            }
            for index in 0..count {
                let text = if names.is_null() {
                    fallback
                } else {
                    *names.add(index)
                };
                let ty = cbm_rust_parse_type_text(
                    self.arena.cast(),
                    text,
                    self.module,
                    null(),
                );
                ffi_output::write(types.add(index), ty);
            }
            ffi_output::write(types.add(count), null());
            types
        }
    }

    /// # Safety
    /// The native registry and all borrowed type names stay live.
    unsafe fn add_type(&self, qualified: Name, short: Name, interface: bool) {
        // SAFETY: The callback registers these borrowed names in the live arena.
        unsafe {
            cbm_rust_local_add_type(self.registry, qualified, short, interface);
            cbm_rust_trait_index_put(
                self.type_index,
                self.arena,
                qualified,
                cbm_rust_local_type_count(self.registry) - 1,
            );
        }
    }

    /// # Safety
    /// Definition records and their strings must belong to the live extraction.
    unsafe fn types(&self) {
        // SAFETY: The context owns the current mutable registry and its type index.
        unsafe {
            for index in 0..cbm_rust_local_type_count(self.registry) {
                let name =
                    cbm_rust_trait_registry_row(self.registry, index).name;
                if !name.is_null() {
                    cbm_rust_trait_index_put(
                        self.type_index,
                        self.arena,
                        name,
                        index,
                    );
                }
            }
            for index in 0..self.count {
                let def = cbm_rust_local_def(self.result, index);
                if def.qualified_name.is_null()
                    || def.name.is_null()
                    || !cbm_label_is_type_like(def.label)
                {
                    continue;
                }
                let label = CStr::from_ptr(def.label).to_bytes();
                self.add_type(
                    def.qualified_name,
                    def.name,
                    matches!(label, b"Interface" | b"Trait"),
                );
            }
        }
    }

    /// # Safety
    /// Definition records and their strings must belong to the live extraction.
    unsafe fn routines(&self, trait_index: &TraitIndex) {
        // SAFETY: The callbacks use the same arena and registry throughout this pass.
        unsafe {
            for index in 0..self.count {
                let def = cbm_rust_local_def(self.result, index);
                if def.qualified_name.is_null()
                    || def.name.is_null()
                    || def.label.is_null()
                {
                    continue;
                }
                let label = CStr::from_ptr(def.label).to_bytes();
                if !matches!(label, b"Function" | b"Method") {
                    continue;
                }
                let mut flags = if def.is_abstract { ABSTRACT } else { 0 };
                let mut trait_name = null();
                if !def.impl_trait.is_null() {
                    flags |= TRAIT_IMPL;
                    trait_name = cbm_rust_canonical_impl_trait(
                        self.arena,
                        trait_index,
                        def.impl_trait,
                        self.module,
                    );
                }
                let returns =
                    self.parsed_types(def.return_types, def.return_type);
                let (names, types) = if !def.signature_text.is_null()
                    || def.signature_count > 0
                {
                    let mut module = self.module;
                    (
                        null(),
                        cbm_type_materialize_signature_params(
                            self.arena,
                            def.signature_text,
                            def.signature_count,
                            parse_parameter,
                            std::ptr::from_mut(&mut module).cast(),
                        ),
                    )
                } else {
                    (def.param_names, self.parsed_types(def.param_types, null()))
                };
                let signature =
                    cbm_type_func(self.arena.cast(), names, types, returns);
                let receiver = if label == b"Method" {
                    def.receiver
                } else {
                    null()
                };
                if !receiver.is_null()
                    && cbm_rust_trait_index_get(self.type_index, receiver) < 0
                {
                    let name = CStr::from_ptr(receiver).to_bytes();
                    let short = name
                        .iter()
                        .rposition(|&byte| byte == b'.')
                        .map_or(receiver, |dot| {
                            cbm_arena_strdup(self.arena, receiver.add(dot + 1))
                                .cast_const()
                        });
                    self.add_type(receiver, short, false);
                }
                let routine = Routine {
                    qualified: def.qualified_name,
                    name: def.name,
                    receiver,
                    signature,
                    trait_name,
                    flags,
                };
                ffi_output::written(&routine, 1);
                cbm_rust_local_add_routine(self.registry, &routine);
            }
        }
    }
}

/// # Safety
/// The caller owns the initialized registry, extraction, and both table views.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_register_local_defs(file: &FileDefs) {
    // SAFETY: The registry and its build indices are exclusively borrowed here.
    unsafe {
        file.types();
        let index = &mut *file.trait_index;
        index.count = cbm_rust_local_type_count(file.registry);
        cbm_rust_build_trait_name_index(file.arena, index);
        file.routines(index);
    }
}
