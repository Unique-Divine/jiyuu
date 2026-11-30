//! Resolve trait names while assembling the Rust type registry.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, null};

use crate::ffi_output;
use crate::native_type_registry::{
    Arena, RegisteredType, TypeRegistry, cbm_arena_alloc,
};
use crate::php_names::cbm_arena_sprintf;
use crate::rust_path::{cbm_rust_path_normalize, cbm_rust_path_prelude};

type Name = *const c_char;
type Memo = c_void;

#[repr(C)]
pub(super) struct TraitIndex {
    registry: *const TypeRegistry,
    unique: *mut Memo,
    ambiguous: *mut Memo,
    pub(super) count: c_int,
}

#[repr(C)]
pub(super) struct TraitRow {
    pub(super) name: Name,
    is_interface: bool,
}

unsafe extern "C" {
    pub(super) fn cbm_rust_trait_registry_row(
        registry: *const TypeRegistry,
        index: c_int,
    ) -> TraitRow;
    pub(super) fn cbm_rust_trait_index_get(
        memo: *const Memo,
        key: Name,
    ) -> c_int;
    pub(super) fn cbm_rust_trait_index_put(
        memo: *mut Memo,
        arena: *mut Arena,
        key: Name,
        value: c_int,
    );
    pub(super) fn cbm_rust_registry_embedded(
        row: *mut RegisteredType,
    ) -> *mut *mut Name;
}

impl TraitIndex {
    /// # Safety
    /// The lookup key and this registry's build-time tables must stay live.
    unsafe fn lookup(&self, key: Name) -> Name {
        // SAFETY: C owns the initialized memos and registry.
        unsafe {
            if key.is_null()
                || cbm_rust_trait_index_get(self.ambiguous, key) >= 0
            {
                return null();
            }
            let index = cbm_rust_trait_index_get(self.unique, key);
            if !(0..self.count).contains(&index) {
                return null();
            }
            cbm_rust_trait_registry_row(self.registry, index).name
        }
    }

    /// # Safety
    /// The borrowed key and type rows stay live as long as the build index.
    unsafe fn insert(
        &self,
        arena: *mut Arena,
        key: Name,
        index: c_int,
        name: Name,
    ) {
        // SAFETY: Keys are borrowed from the terminated QN for this row.
        unsafe {
            if *key == 0 {
                return;
            }
            let previous = cbm_rust_trait_index_get(self.unique, key);
            if previous < 0 {
                cbm_rust_trait_index_put(self.unique, arena, key, index);
                return;
            }
            let other =
                cbm_rust_trait_registry_row(self.registry, previous).name;
            if !other.is_null() && CStr::from_ptr(other) != CStr::from_ptr(name)
            {
                cbm_rust_trait_index_put(self.ambiguous, arena, key, 1);
            }
        }
    }
}

/// # Safety
/// The index borrows a live registry and newly cleared native memos.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_build_trait_name_index(
    arena: *mut Arena,
    index: &TraitIndex,
) {
    if arena.is_null() || index.registry.is_null() {
        return;
    }
    // SAFETY: Each registered trait lends a NUL-terminated name owned by the arena.
    unsafe {
        for position in 0..index.count {
            let row = cbm_rust_trait_registry_row(index.registry, position);
            if !row.is_interface || row.name.is_null() {
                continue;
            }
            let name = CStr::from_ptr(row.name).to_bytes();
            index.insert(arena, row.name, position, row.name);
            for (offset, &byte) in name.iter().enumerate() {
                if byte == b'.' && offset + 1 < name.len() {
                    index.insert(
                        arena,
                        row.name.add(offset + 1),
                        position,
                        row.name,
                    );
                }
            }
        }
    }
}

/// # Safety
/// Each non-null name is NUL-terminated and the index remains live.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_canonical_impl_trait(
    arena: *mut Arena,
    index: &TraitIndex,
    raw: Name,
    module: Name,
) -> Name {
    if arena.is_null() || index.registry.is_null() || raw.is_null() {
        return null();
    }
    // SAFETY: The raw name, module, and registry are borrowed for this lookup.
    unsafe {
        let mut spelling = CStr::from_ptr(raw).to_bytes();
        let full_len = spelling.len();
        while spelling
            .first()
            .is_some_and(|&byte| libc::isspace(byte.into()) != 0)
        {
            spelling = &spelling[1..];
        }
        spelling = spelling
            .strip_prefix(b"dyn ")
            .or_else(|| spelling.strip_prefix(b"impl "))
            .unwrap_or(spelling);
        let normalized = cbm_rust_path_normalize(
            arena.cast(),
            raw.add(full_len - spelling.len()),
        );
        if normalized.is_null() || *normalized == 0 {
            return null();
        }
        let name = CStr::from_ptr(normalized).to_bytes();
        let relative = name.strip_prefix(b"self.").unwrap_or(name);
        if !module.is_null()
            && !relative.is_empty()
            && !relative.starts_with(b"crate.")
            && !relative.starts_with(b"super.")
        {
            let local = cbm_arena_sprintf(
                arena,
                ffi_output::c_str(c"%s.%s"),
                module,
                normalized.add(name.len() - relative.len()),
            );
            let local = index.lookup(local);
            if !local.is_null() {
                return local;
            }
        }
        let exact = index.lookup(normalized);
        if !exact.is_null() {
            return exact;
        }
        if !name.contains(&b'.') {
            let prelude = index.lookup(cbm_rust_path_prelude(normalized));
            if !prelude.is_null() {
                return prelude;
            }
        }
        let suffix = if let Some(suffix) = name.strip_prefix(b"crate.") {
            suffix
        } else {
            let mut suffix = name;
            while let Some(rest) = suffix.strip_prefix(b"super.") {
                suffix = rest;
            }
            suffix
        };
        index.lookup(normalized.add(name.len() - suffix.len()))
    }
}

/// # Safety
/// The row may be updated in place and its names remain live in the arena.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_registered_type_add_embedded(
    arena: *mut Arena,
    row: *mut RegisteredType,
    name: Name,
) {
    if arena.is_null() || row.is_null() || name.is_null() {
        return;
    }
    // SAFETY: The caller lends the row and its terminated array of trait names.
    unsafe {
        let name_bytes = CStr::from_ptr(name);
        if name_bytes.is_empty() {
            return;
        }
        let field = cbm_rust_registry_embedded(row);
        let previous = *field;
        let mut count = 0;
        if !previous.is_null() {
            while !(*previous.add(count)).is_null() {
                if CStr::from_ptr(*previous.add(count)) == name_bytes {
                    return;
                }
                count += 1;
            }
        }
        let Some(bytes) = (count + 2).checked_mul(size_of::<Name>()) else {
            return;
        };
        let entries = cbm_arena_alloc(arena, bytes).cast::<Name>();
        if entries.is_null() {
            return;
        }
        if count > 0 {
            ptr::copy_nonoverlapping(previous, entries, count);
            ffi_output::written(entries, count);
        }
        ffi_output::write(entries.add(count), name);
        ffi_output::write(entries.add(count + 1), null());
        ffi_output::write(field, entries);
    }
}
