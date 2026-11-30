//! Group C# type declarations by their namespace, parent, and owner.

use super::super::NAME_CAPACITY;
use super::super::dispatch::declarations::Full;
use super::super::scope::{Region, Type};
use super::{Allocate, Entity, NONE, POOL, initialized};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get, cbm_ht_set};
use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write as _;
use std::{ptr, slice};

const KEY_CAPACITY: usize = NAME_CAPACITY + 64;
const ENTITY_CAPACITY: c_int = 1024;

#[repr(C)]
struct Declaration {
    file: c_int,
    local: c_int,
}

#[repr(C)]
struct Source {
    types: *mut Type,
    regions: *const Region,
    count: c_int,
    unit: c_int,
    assembly: c_int,
    test: bool,
    stub: bool,
}

#[repr(C)]
struct Builder {
    index: *mut c_void,
    entities: *mut *mut Entity,
    count: *mut c_int,
    capacity: *mut c_int,
    keys: *mut HashTable,
    files: c_int,
    source: unsafe extern "C" fn(*const c_void, c_int) -> Source,
    allocate: Allocate,
    allocate_entities: Allocate,
    free_entities: unsafe extern "C" fn(*mut c_void),
    duplicate_key:
        unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
    mark_type: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
}

type TreeType<'a> = (c_int, c_int, c_int, &'a CStr);

impl Source {
    fn namespace(&self, declaration: &Type) -> c_int {
        // SAFETY: The declaration identifies a region in its own file.
        unsafe { (*self.regions.add(declaration.region as usize)).namespace }
    }

    fn tree_key<'a>(&self, declaration: &Type) -> TreeType<'a> {
        // SAFETY: Declaration names live in the arena through the complete build.
        let name = unsafe { CStr::from_ptr(declaration.name) };
        (
            self.namespace(declaration),
            self.unit,
            declaration.arity,
            name,
        )
    }
}

impl Builder {
    fn file(&self, index: c_int) -> Source {
        unsafe { (self.source)(self.index, index) }
    }

    fn allocate_rows<T>(&self, count: c_int) -> Option<*mut T> {
        let bytes = (count as usize).checked_mul(size_of::<T>())?;
        let rows = unsafe { (self.allocate)(self.index, bytes) }.cast::<T>();
        (!rows.is_null()).then_some(rows)
    }

    fn trees(&self) -> Option<HashSet<TreeType<'_>>> {
        let mut partials = HashSet::new();
        for id in 0..self.files {
            let file = self.file(id);
            if file.assembly >= 0 {
                continue;
            }
            let types = unsafe { initialized(file.types, file.count) };
            for declaration in types.iter().filter(|t| t.outer < 0 && t.partial)
            {
                let key = file.tree_key(declaration);
                if !partials.contains(&key) {
                    partials.try_reserve(1).ok()?;
                    partials.insert(key);
                }
            }
        }
        Some(partials)
    }

    fn entity(
        &self,
        namespace: c_int,
        parent: c_int,
        owner: c_int,
        declaration: &Type,
    ) -> Option<c_int> {
        let mut key = [0; KEY_CAPACITY];
        let scope = if parent >= 0 { parent } else { namespace };
        let marker = if parent >= 0 { 'E' } else { 'N' };
        let arity = declaration.arity;
        let mut writer = &mut key[..];
        write!(writer, "{marker}{scope}\x1f{owner}\x1f{arity}\x1f").ok()?;
        // SAFETY: The scope reader stores declaration names as C strings in the arena.
        let name = unsafe { CStr::from_ptr(declaration.name) };
        writer.write_all(name.to_bytes_with_nul()).ok()?;
        ffi_output::bytes(&key);
        let key = key.as_ptr().cast();
        let found = unsafe { cbm_ht_get(self.keys, key) } as isize;
        if found > 0 {
            return Some((found - 1) as c_int);
        }

        // SAFETY: The caller owns the growing entity table and its counters.
        let (id, capacity) = unsafe { (*self.count, *self.capacity) };
        if id >= capacity {
            let next = if capacity > 0 {
                capacity.checked_mul(2)?
            } else {
                ENTITY_CAPACITY
            };
            let bytes = (next as usize).checked_mul(size_of::<Entity>())?;
            let rows = unsafe { (self.allocate_entities)(self.index, bytes) }
                .cast::<Entity>();
            if rows.is_null() {
                return None;
            }
            unsafe {
                if id > 0 {
                    ptr::copy_nonoverlapping(*self.entities, rows, id as usize);
                    ffi_output::written(rows, id as usize);
                }
                (self.free_entities)((*self.entities).cast());
                *self.entities = rows;
                *self.capacity = next;
            }
        }
        let stored = unsafe { (self.duplicate_key)(self.index, key) };
        if stored.is_null() {
            return None;
        }
        let shared_parts = if parent >= 0 {
            unsafe { (*(*self.entities).add(parent as usize)).shared_parts }
        } else {
            owner == POOL
        };
        let row = Entity {
            namespace,
            parent,
            owner,
            twin: NONE,
            stub: NONE,
            shared_parts,
            name: declaration.name,
            arity,
            kind: declaration.kind,
            all_test: true,
            ..Entity::default()
        };
        // SAFETY: The entity row fits the table, and the key lives in the arena.
        unsafe {
            let output = (*self.entities).add(id as usize);
            output.write(row);
            ffi_output::written(output, 1);
            *self.count = id + 1;
            cbm_ht_set(
                self.keys,
                stored,
                ptr::without_provenance_mut((id + 1) as usize),
            );
        }
        Some(id)
    }

    fn append(
        &self,
        entity: &mut Entity,
        file: &Source,
        id: c_int,
        local: c_int,
        declaration: &Type,
    ) -> Option<()> {
        let count = entity.declaration_count;
        if count >= entity.declaration_capacity {
            let capacity = if entity.declaration_capacity > 0 {
                entity.declaration_capacity.checked_mul(2)?
            } else {
                2
            };
            let rows: *mut Declaration = self.allocate_rows(capacity)?;
            if count > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(
                        entity.declarations.cast(),
                        rows,
                        count as usize,
                    );
                    ffi_output::written(rows, count as usize);
                };
            }
            entity.declarations = rows.cast();
            entity.declaration_capacity = capacity;
        }
        // SAFETY: The declaration array has space for one more initialized row.
        unsafe {
            let row = entity
                .declarations
                .cast::<Declaration>()
                .add(count as usize);
            row.write(Declaration { file: id, local });
            ffi_output::written(row, 1);
        };
        entity.declaration_count += 1;
        entity.any_product |= !file.test;
        entity.all_test &= file.test;
        entity.has_implementation |= !file.stub;
        entity.partial_implementation |= !file.stub && declaration.partial;
        entity.incomplete |= declaration.incomplete;
        Some(())
    }

    fn build(&self) -> Option<()> {
        let partials = self.trees()?;
        for id in 0..self.files {
            let file = self.file(id);
            for local in 0..file.count {
                // SAFETY: Each file's declarations are initialized in parent-first order.
                let row = unsafe { file.types.add(local as usize) };
                let declaration = unsafe { &*row };
                let (namespace, parent, owner) = if declaration.outer >= 0 {
                    let outer = unsafe {
                        (*file.types.add(declaration.outer as usize)).entity
                    };
                    (NONE, outer, 0)
                } else {
                    let owner = if file.assembly >= 0 {
                        file.assembly
                    } else if declaration.partial
                        || partials.contains(&file.tree_key(declaration))
                    {
                        POOL
                    } else {
                        -(file.unit + 2)
                    };
                    (file.namespace(declaration), NONE, owner)
                };
                let entity =
                    self.entity(namespace, parent, owner, declaration)?;
                let entry =
                    unsafe { &mut *(*self.entities).add(entity as usize) };
                self.append(entry, &file, id, local, declaration)?;
                if !unsafe { (self.mark_type)(self.index, declaration.name) } {
                    return None;
                }
                unsafe { (*row).entity = entity };
            }
        }
        Some(())
    }

    fn fulls(&self, entity: &mut Entity) -> Option<()> {
        let decls = unsafe {
            initialized(
                entity.declarations.cast::<Declaration>(),
                entity.declaration_count,
            )
        };
        let complete = || {
            decls.iter().filter_map(move |row| {
                let source = self.file(row.file);
                let declaration =
                    unsafe { &*source.types.add(row.local as usize) };
                (!source.stub && !declaration.partial).then_some(Full {
                    unit: source.unit,
                    file: row.file,
                    declaration: row.local,
                })
            })
        };
        let count = complete().count();
        if count < 2 {
            return Some(());
        }
        let fulls: *mut Full = self.allocate_rows(count as c_int)?;
        for (i, row) in complete().enumerate() {
            unsafe { fulls.add(i).write(row) };
        }
        let fulls = unsafe { slice::from_raw_parts_mut(fulls, count) };
        fulls.sort_unstable_by_key(|row| (row.unit, row.file, row.declaration));
        let mut units = 0;
        let mut product = 0;
        for group in fulls.chunk_by(|a, b| a.unit == b.unit) {
            units += 1;
            product +=
                c_int::from(group.iter().any(|row| !self.file(row.file).test));
        }
        if units >= 2 {
            ffi_output::rows(fulls);
            entity.full = fulls.as_mut_ptr().cast();
            entity.full_count = count as c_int;
            entity.full_units = units;
            entity.product_full_units = product;
        }
        Some(())
    }

    fn units(&self, entity: &mut Entity) -> Option<()> {
        let decls = unsafe {
            initialized(
                entity.declarations.cast::<Declaration>(),
                entity.declaration_count,
            )
        };
        let units: *mut c_int = self.allocate_rows(entity.declaration_count)?;
        entity.units = units;
        if decls.is_empty() {
            return Some(());
        }
        for (i, row) in decls.iter().enumerate() {
            unsafe { units.add(i).write(self.file(row.file).unit) };
        }
        let units = unsafe { slice::from_raw_parts_mut(units, decls.len()) };
        units.sort_unstable();
        let mut distinct = 1;
        for i in 1..units.len() {
            if units[i] != units[distinct - 1] {
                units[distinct] = units[i];
                distinct += 1;
            }
        }
        ffi_output::rows(&units[..distinct]);
        entity.unit_count = distinct as c_int;
        Some(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_entities(
    builder: *const Builder,
) -> bool {
    // SAFETY: The caller owns the native build state, arena, and callbacks.
    (unsafe { &*builder }).build().is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_entity_fulls(
    builder: *const Builder,
) -> bool {
    // SAFETY: The builder has exclusive access to the completed entity array.
    let builder = unsafe { &*builder };
    let count = unsafe { *builder.count };
    if count == 0 {
        return true;
    }
    let entities =
        unsafe { slice::from_raw_parts_mut(*builder.entities, count as usize) };
    entities
        .iter_mut()
        .all(|entity| builder.fulls(entity).is_some())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_entity_units(
    builder: *const Builder,
) -> bool {
    // SAFETY: The builder has exclusive access to the completed entity array.
    let builder = unsafe { &*builder };
    let count = unsafe { *builder.count };
    if count == 0 {
        return true;
    }
    let entities =
        unsafe { slice::from_raw_parts_mut(*builder.entities, count as usize) };
    entities
        .iter_mut()
        .all(|entity| builder.units(entity).is_some())
}
