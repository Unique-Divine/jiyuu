//! Order C# entities by scope and link declarations shared across projects.

mod build;
mod lookup;
mod members;

use crate::ffi_output;
use std::cmp::Ordering;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ops::Range, slice};

const NONE: c_int = -1;
const POOL: c_int = -1;
const AMBIGUOUS: c_int = -2;

// These layouts match cs_entity_t and cs_named_t in the native index.
#[repr(C)]
#[derive(Default)]
pub(super) struct Entity {
    namespace: c_int,
    parent: c_int,
    owner: c_int,
    pub(super) twin: c_int,
    used: bool,
    stub: c_int,
    rival_known: bool,
    rival: bool,
    name: *const c_char,
    arity: c_int,
    pub(super) kind: u8,
    pub(super) declarations: *mut c_void,
    pub(super) declaration_count: c_int,
    declaration_capacity: c_int,
    units: *mut c_int,
    unit_count: c_int,
    pub(super) bases: *mut c_int,
    pub(super) base_count: c_int,
    binds: *mut c_void,
    full: *mut c_void,
    full_count: c_int,
    full_units: c_int,
    product_full_units: c_int,
    pub(super) open: bool,
    pub(super) open_any: bool,
    pub(super) incomplete: bool,
    any_product: bool,
    all_test: bool,
    has_implementation: bool,
    partial_implementation: bool,
    shared_parts: bool,
    joined: bool,
}

#[repr(C)]
struct Named {
    scope: c_int,
    name: *const c_char,
    arity: c_int,
    owner: c_int,
    entity: c_int,
}

impl Named {
    fn key(&self) -> (c_int, &CStr, c_int) {
        // SAFETY: Entity names are immutable C strings in the arena.
        (self.scope, unsafe { CStr::from_ptr(self.name) }, self.arity)
    }

    fn compare(&self, other: &Self) -> Ordering {
        self.key()
            .cmp(&other.key())
            .then_with(|| self.owner.cmp(&other.owner))
            .then_with(|| self.entity.cmp(&other.entity))
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NameTables {
    top: *mut Named,
    top_count: c_int,
    nested: *mut Named,
    nested_count: c_int,
}

type Allocate = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;

unsafe fn initialized<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        // SAFETY: The caller supplies the complete initialized table.
        unsafe { slice::from_raw_parts(rows, count as usize) }
    }
}

fn named_range(
    rows: &[Named],
    scope: c_int,
    name: &CStr,
    arity: c_int,
) -> Range<usize> {
    let key = (scope, name, arity);
    let start = rows.partition_point(|row| row.key() < key);
    let end = start + rows[start..].partition_point(|row| row.key() == key);
    start..end
}

fn with_owner(rows: &[Named], owner: c_int) -> Option<&Named> {
    let mut low = 0;
    let mut high = rows.len();
    while low < high {
        let mid = low + (high - low) / 2;
        match rows[mid].owner.cmp(&owner) {
            Ordering::Less => low = mid + 1,
            Ordering::Greater => high = mid,
            Ordering::Equal => return Some(&rows[mid]),
        }
    }
    None
}

fn has_rival(
    entities: &mut [Entity],
    assemblies: &[Named],
    shared: usize,
) -> bool {
    let parts = &entities[shared];
    if !parts.rival_known {
        let pool = parts.owner == POOL;
        let rival = parts.rival
            || assemblies.iter().any(|row| {
                let assembly = &entities[row.entity as usize];
                assembly.has_implementation
                    && !(pool && assembly.partial_implementation)
            });
        entities[shared].rival = rival;
        entities[shared].rival_known = true;
    }
    entities[shared].rival
}

fn join_twins(entities: &mut [Entity], top: &[Named], nested: &[Named]) {
    for id in 0..entities.len() {
        let entity = &entities[id];
        // SAFETY: Entity names are supplied by the scope reader and live in the arena.
        let name = unsafe { CStr::from_ptr(entity.name) };
        let (twin, joined) = if entity.parent >= 0 {
            let parent = &entities[entity.parent as usize];
            if parent.twin < 0 {
                continue;
            }
            let bounds = named_range(nested, parent.twin, name, entity.arity);
            let twin = nested[bounds].first().map_or(NONE, |row| row.entity);
            (twin, twin >= 0 && parent.joined)
        } else {
            if entity.owner < 0
                || (entity.has_implementation && !entity.partial_implementation)
            {
                continue;
            }
            let candidates =
                &top[named_range(top, entity.namespace, name, entity.arity)];
            let split = candidates.partition_point(|row| row.owner < 0);
            let (shared, assemblies) = candidates.split_at(split);
            let was_joined = entity.joined;
            if entity.has_implementation {
                (
                    with_owner(shared, POOL).map_or(NONE, |row| row.entity),
                    was_joined,
                )
            } else if let [candidate] = shared
                && entities[candidate.entity as usize].unit_count == 1
                && !has_rival(entities, assemblies, candidate.entity as usize)
            {
                (candidate.entity, true)
            } else {
                (NONE, was_joined)
            }
        };

        let entity = &mut entities[id];
        entity.twin = twin;
        entity.joined = joined;
        if twin >= 0 {
            let parts = &entities[twin as usize];
            let (incomplete, any_product, all_test) =
                (parts.incomplete, parts.any_product, parts.all_test);
            let entity = &mut entities[id];
            entity.incomplete |= incomplete;
            entity.any_product |= any_product;
            entity.all_test &= all_test;
            let contract = !entity.has_implementation;

            let parts = &mut entities[twin as usize];
            parts.used = true;
            if contract {
                parts.stub = if parts.stub == NONE {
                    id as c_int
                } else {
                    AMBIGUOUS
                };
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_named(
    index: *mut c_void,
    allocate: Allocate,
    entities: *const Entity,
    count: c_int,
    out: *mut NameTables,
) -> bool {
    // SAFETY: The native build supplies the complete entity table and its arena allocator.
    let entities = unsafe { initialized(entities, count) };
    let top_count = entities.iter().filter(|entity| entity.parent < 0).count();
    let nested_count = entities.len() - top_count;
    let top: *mut Named =
        unsafe { allocate(index, top_count * size_of::<Named>()) }.cast();
    let nested: *mut Named =
        unsafe { allocate(index, nested_count * size_of::<Named>()) }.cast();
    if top.is_null() || nested.is_null() {
        return false;
    }

    let (mut top_index, mut nested_index) = (0, 0);
    for (id, entity) in entities.iter().enumerate() {
        let is_nested = entity.parent >= 0;
        let row = Named {
            scope: if is_nested {
                entity.parent
            } else {
                entity.namespace
            },
            name: entity.name,
            arity: entity.arity,
            owner: entity.owner,
            entity: id as c_int,
        };
        // SAFETY: Both arrays have one allocated slot for each corresponding entity.
        if is_nested {
            unsafe { nested.add(nested_index).write(row) };
            nested_index += 1;
        } else {
            unsafe { top.add(top_index).write(row) };
            top_index += 1;
        }
    }
    // SAFETY: Every entry is initialized and the tables do not overlap.
    if top_count > 1 {
        unsafe { slice::from_raw_parts_mut(top, top_count) }
            .sort_unstable_by(Named::compare);
    }
    if nested_count > 1 {
        unsafe { slice::from_raw_parts_mut(nested, nested_count) }
            .sort_unstable_by(Named::compare);
    }
    let tables = NameTables {
        top,
        top_count: top_count as c_int,
        nested,
        nested_count: nested_count as c_int,
    };
    unsafe {
        ffi_output::written(top, top_count);
        ffi_output::written(nested, nested_count);
        ffi_output::write(out, tables);
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_entity_twins(
    entities: *mut Entity,
    count: c_int,
    tables: *const NameTables,
) {
    if count == 0 {
        return;
    }
    // SAFETY: Entity rows are exclusive to the builder and name tables are finalized.
    let entities =
        unsafe { slice::from_raw_parts_mut(entities, count as usize) };
    let tables = unsafe { &*tables };
    let top = unsafe { initialized(tables.top, tables.top_count) };
    let nested = unsafe { initialized(tables.nested, tables.nested_count) };
    join_twins(entities, top, nested);
    ffi_output::rows(entities);
}
