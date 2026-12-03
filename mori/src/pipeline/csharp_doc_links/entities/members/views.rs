//! Read the members of a type and the shared declarations that belong to it.

use super::super::super::dispatch::{Context, member_candidates::Spans};
use super::super::{Entity, NONE, lookup::visible};
use super::{
    Builder, Extra, MemberQuery, MemberRef, initialized, member_range, name,
    range,
};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;

const KEY_BYTES: usize = 513 + 64;
const MAX_FOREIGN: usize = 64;
const PARTS: c_int = 4;
const LIMIT: c_int = 5;
const TEST: u8 = 1;

fn view(entities: &[Entity], entity: c_int) -> impl Iterator<Item = c_int> {
    [entity, entities[entity as usize].twin]
        .into_iter()
        .filter(|&id| id >= 0)
}

#[repr(C)]
struct RowIndex {
    builder: *const Builder,
    entities: *const Entity,
    entity_count: c_int,
    members: *const MemberRef,
    member_count: c_int,
}

impl RowIndex {
    fn spans(&self, query: &MemberQuery) -> Spans {
        let entities = unsafe { initialized(self.entities, self.entity_count) };
        let mut spans = Spans::default();
        for entity in view(entities, query.entity) {
            let query = MemberQuery { entity, ..*query };
            let mut high = 0;
            let low = unsafe {
                member_range(
                    self.builder,
                    self.members,
                    self.member_count,
                    &query,
                    &mut high,
                )
            };
            if low < high {
                spans.low[spans.count as usize] = low;
                spans.high[spans.count as usize] = high;
                spans.count += 1;
                spans.total += high - low;
            }
        }
        spans
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_member_spans(
    index: *const RowIndex,
    query: *const MemberQuery,
    out: *mut Spans,
) {
    // SAFETY: The native caller supplies a live sorted table and query.
    let (index, query) = unsafe { (&*index, &*query) };
    unsafe { ffi_output::write(out, index.spans(query)) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_query_member_spans(
    index: *const RowIndex,
    query: *const MemberQuery,
    constructors: bool,
    out: *mut Spans,
) {
    // SAFETY: Both names belong to the published index or the live query.
    let (index, query) = unsafe { (&*index, &*query) };
    let entity = unsafe { &*index.entities.add(query.entity as usize) };
    let spans = if !constructors && name(query.name) == name(entity.name) {
        Spans::default()
    } else {
        index.spans(query)
    };
    unsafe { ffi_output::write(out, spans) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_declares_default_constructor(
    index: *const RowIndex,
    entity: c_int,
) -> bool {
    // SAFETY: The entity and member references identify live rows in this index.
    let index = unsafe { &*index };
    let name = unsafe { (*index.entities.add(entity as usize)).name };
    let spans = index.spans(&MemberQuery {
        entity,
        name,
        group: 1,
        signature: c"".as_ptr(),
    });
    let builder = unsafe { &*index.builder };
    spans.indices().any(|row| {
        let member = unsafe { &*index.members.add(row) };
        !builder.member(member).is_static
    })
}

#[repr(C)]
struct ExtraIndex {
    entities: *const Entity,
    entity_count: c_int,
    extras: *const Extra,
    extra_count: c_int,
}

#[repr(C)]
struct PartQuery {
    entity: c_int,
    name: *const c_char,
    arity: c_int,
    types_only: bool,
}

struct ExtraResult {
    why: c_int,
    visits: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_unseen_part_reason(
    index: *const ExtraIndex,
    context: *const Context,
    query: *const PartQuery,
    require_used: bool,
    work: Option<unsafe extern "C" fn(u64)>,
) -> c_int {
    // SAFETY: The caller identifies a live entity in the published extra-member index.
    let (index, query) = unsafe { (&*index, &*query) };
    if require_used
        && !unsafe { (*index.entities.add(query.entity as usize)).used }
    {
        return NONE;
    }
    let result = unseen_part(index, unsafe { &*context }, query);
    if let Some(work) = work {
        unsafe { work(result.visits) };
    }
    result.why
}

fn unseen_part(
    index: &ExtraIndex,
    context: &Context,
    query: &PartQuery,
) -> ExtraResult {
    // SAFETY: The builder publishes complete immutable rows to lookup workers.
    let extras = unsafe { initialized(index.extras, index.extra_count) };
    let entities = unsafe { initialized(index.entities, index.entity_count) };
    let written = name(query.name);
    let key = (query.entity, written, query.arity.max(0));
    let (low, high) = range(extras, |row| row.key().cmp(&key));
    let matching = &extras[low as usize..high as usize];
    let mut visits = 0;
    for row in matching.iter().take(MAX_FOREIGN) {
        visits += 1;
        if visible(entities, context, row.entity) {
            return ExtraResult { why: PARTS, visits };
        }
    }
    if matching.len() > MAX_FOREIGN {
        return ExtraResult { why: LIMIT, visits };
    }
    let mut why = NONE;
    if !query.types_only {
        let key = (query.entity, written, NONE);
        let (low, high) = range(extras, |row| row.key().cmp(&key));
        if low < high && (extras[low as usize].product || !context.product) {
            why = PARTS;
        }
    }
    ExtraResult { why, visits }
}

fn special_key(
    output: &mut [u8; KEY_BYTES],
    product: bool,
    entity: c_int,
    name: &CStr,
) -> Option<()> {
    let mut rest = output.as_mut_slice();
    let prefix = if product { 'P' } else { 'A' };
    write!(rest, "{prefix}{entity}\x1f").ok()?;
    rest.write_all(name.to_bytes_with_nul()).ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_mark_special(
    index: *mut c_void,
    table: *mut HashTable,
    mark: unsafe extern "C" fn(
        *mut c_void,
        *mut HashTable,
        *const c_char,
    ) -> bool,
    entity: c_int,
    written: *const c_char,
    class: u8,
) -> bool {
    // SAFETY: The declaration's name and the writable index live for the call.
    let written = unsafe { CStr::from_ptr(written) };
    let mut key = [0; KEY_BYTES];
    if special_key(&mut key, false, entity, written).is_none() {
        return true;
    }
    unsafe { ffi_output::written(key.as_ptr(), key.len()) };
    if !unsafe { mark(index, table, key.as_ptr().cast()) } {
        return false;
    }
    key[0] = b'P';
    class & TEST != 0 || unsafe { mark(index, table, key.as_ptr().cast()) }
}

#[repr(C)]
struct SpecialIndex {
    entities: *const Entity,
    entity_count: c_int,
    table: *const HashTable,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_declares_special(
    index: *const SpecialIndex,
    context: *const Context,
    entity: c_int,
    written: *const c_char,
    visits: *mut u64,
) -> bool {
    // SAFETY: All indexed tables and the query name live for the call.
    let (index, context, written) =
        unsafe { (&*index, &*context, CStr::from_ptr(written)) };
    let entities = unsafe { initialized(index.entities, index.entity_count) };
    let mut count = 0;
    let mut key = [0; KEY_BYTES];
    let found = view(entities, entity).any(|id| {
        count += 1;
        special_key(&mut key, context.product, id, written).is_some()
            && unsafe {
                ffi_output::written(key.as_ptr(), key.len());
                !cbm_ht_get(index.table, key.as_ptr().cast()).is_null()
            }
    });
    unsafe { ffi_output::write(visits, count) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csharp_doc_links::scope::files::File;
    use std::ptr::null;

    #[test]
    fn nested_members_report_limit_before_the_next_visible_row() {
        let mut file = File::default();
        file.unit = NONE;
        // SAFETY: No unit table is used for a product file without a unit.
        let context = unsafe { Context::at(null(), &file, null(), 0, 0, NONE) };
        let query = PartQuery {
            entity: 0,
            name: c"Nested".as_ptr(),
            arity: 0,
            types_only: true,
        };
        for (count, visible, reason) in [
            (64, None, NONE),
            (65, None, LIMIT),
            (65, Some(64), LIMIT),
            (65, Some(63), PARTS),
        ] {
            let extras: [Extra; 65] = std::array::from_fn(|i| Extra {
                twin: query.entity,
                name: query.name,
                arity: query.arity,
                entity: i as c_int,
                product: Some(i) == visible,
            });
            let entities: [Entity; 65] = std::array::from_fn(|i| Entity {
                any_product: Some(i) == visible,
                ..Entity::default()
            });
            let index = ExtraIndex {
                entities: entities.as_ptr(),
                entity_count: entities.len() as c_int,
                extras: extras.as_ptr(),
                extra_count: count,
            };
            let result = unseen_part(&index, &context, &query);
            assert_eq!(result.why, reason, "count={count}, visible={visible:?}");
            assert_eq!(result.visits, 64);
        }
    }
}
