//! Find visible type candidates in one C# namespace or declaring type.

use super::super::dispatch::{Context, Found};
use super::{
    Entity, NameTables, Named, POOL, initialized, named_range, with_owner,
};
use std::ffi::{CStr, c_char, c_int};

const MAX_FOREIGN: usize = 64;
const SHARED_AMBIGUITY: c_int = 1;
const ASSEMBLY_AMBIGUITY: c_int = 2;
const LIMIT_AMBIGUITY: c_int = 5;

#[repr(C)]
struct TypeIndex {
    entities: *const Entity,
    entity_count: c_int,
    names: NameTables,
}

#[repr(C)]
struct TypeQuery {
    scope: c_int,
    name: *const c_char,
    arity: c_int,
    top: bool,
}

impl Entity {
    fn belongs_to(&self, unit: c_int) -> bool {
        // SAFETY: The index publishes every entity's sorted list of owning units.
        unsafe { initialized(self.units, self.unit_count) }
            .binary_search(&unit)
            .is_ok()
    }
}

pub(super) fn visible(
    entities: &[Entity],
    context: &Context,
    id: c_int,
) -> bool {
    let mut entity = &entities[id as usize];
    if context.product {
        return entity.any_product;
    }
    // A program's global-namespace test types are local to that program.
    while entity.parent >= 0 {
        entity = &entities[entity.parent as usize];
    }
    !(entity.all_test && entity.namespace == 0)
        || entity.belongs_to(context.unit)
}

struct Types<'a> {
    index: &'a TypeIndex,
    entities: &'a [Entity],
    context: &'a Context,
}

impl Types<'_> {
    fn add(&self, found: &mut Found, id: c_int) {
        if visible(self.entities, self.context, id) {
            found.add(b'T', id);
        } else {
            found.invisible = true;
        }
    }

    fn owned_shared<'a>(&self, entries: &'a [Named]) -> Option<&'a Named> {
        if self.context.unit < 0 {
            return None;
        }
        let owner = -(self.context.unit + 2);
        with_owner(entries, owner).or_else(|| {
            entries.last().filter(|parts| {
                parts.owner == POOL
                    && self.entities[parts.entity as usize]
                        .belongs_to(self.context.unit)
            })
        })
    }

    fn foreign_shared(&self, shared: &[Named], found: &mut Found) {
        if shared.len() > MAX_FOREIGN {
            found.count += 2;
            found.why = LIMIT_AMBIGUITY;
            return;
        }
        let before = found.count;
        for row in shared {
            self.add(found, row.entity);
        }
        if found.count - before > 1 {
            found.why = SHARED_AMBIGUITY;
        }
    }

    fn top(&self, query: &TypeQuery, name: &CStr, found: &mut Found) {
        let names = &self.index.names;
        // SAFETY: The index supplies initialized, sorted top-level type entries.
        let top = unsafe { initialized(names.top, names.top_count) };
        let rows = &top[named_range(top, query.scope, name, query.arity)];
        let split = rows.partition_point(|row| row.owner < 0);
        let (shared, assemblies) = rows.split_at(split);
        let owned = if self.context.group >= 0 {
            with_owner(assemblies, self.context.group)
        } else {
            self.owned_shared(shared)
        };
        if let Some(owned) = owned {
            self.add(found, owned.entity);
            return;
        }
        let before = found.count;
        self.foreign_shared(shared, found);
        let shared_count = found.count - before;
        if assemblies.len() > MAX_FOREIGN {
            found.count += 2;
            found.why = LIMIT_AMBIGUITY;
            return;
        }
        let mut joined = false;
        for row in assemblies {
            let entity = &self.entities[row.entity as usize];
            if entity.twin < 0
                || !visible(self.entities, self.context, entity.twin)
            {
                self.add(found, row.entity);
            } else {
                joined |= entity.joined;
            }
        }
        let count = found.count - before;
        if count > 1 && shared_count < 2 {
            found.why = ASSEMBLY_AMBIGUITY;
        }
        found.joined |= joined && count == 1;
    }

    fn nested(&self, query: &TypeQuery, name: &CStr, found: &mut Found) {
        let names = &self.index.names;
        // SAFETY: The index supplies initialized, sorted nested type entries.
        let nested = unsafe { initialized(names.nested, names.nested_count) };
        let outer = &self.entities[query.scope as usize];
        let scopes = std::iter::once(query.scope)
            .chain((outer.twin >= 0).then_some(outer.twin));
        for (i, scope) in scopes.enumerate() {
            let rows = &nested[named_range(nested, scope, name, query.arity)];
            if let Some(row) = rows.first() {
                self.add(found, row.entity);
                found.joined |= i > 0 && outer.joined;
                return;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_entity_visible(
    entities: *const Entity,
    count: c_int,
    context: *const Context,
    entity: c_int,
) -> bool {
    // SAFETY: The entity and its context belong to the complete native index.
    visible(
        unsafe { initialized(entities, count) },
        unsafe { &*context },
        entity,
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_add_types(
    index: *const TypeIndex,
    context: *const Context,
    query: *const TypeQuery,
    found: *mut Found,
) {
    // SAFETY: The caller supplies the live lookup context, index and candidate accumulator.
    let (index, context, query, found) =
        unsafe { (&*index, &*context, &*query, &mut *found) };
    let entities = unsafe { initialized(index.entities, index.entity_count) };
    let name = unsafe { CStr::from_ptr(query.name) };
    let types = Types {
        index,
        entities,
        context,
    };
    if query.top {
        types.top(query, name, found);
    } else {
        types.nested(query, name, found);
    }
}
