//! Look through the nearest supertypes when the resolver's inherited lookup is enabled.

use super::super::entities::Entity;
use super::super::scope::namespaces::mori_cs_doclink_find_namespace;
use super::{
    Context, Found, GRAPH_GAP, Lookup, MEMBER_INVISIBLE, MEMBER_RESOLVED,
    MISSING, Query, Resolution, Segment, TEST_ONLY, Use, borrowed,
};
use crate::ffi_output;
use crate::native_hash_table::HashTable;
use std::ffi::{CStr, c_int};
use std::slice;

const MAX_SUPERS: usize = 64;
const MAX_ROOTS: usize = 3;

#[repr(C)]
struct BaseIndex {
    entities: *const Entity,
    count: c_int,
    system_namespace: c_int,
}

#[repr(C)]
struct BindingIndex {
    entities: *const Entity,
    count: c_int,
    namespace_keys: *const HashTable,
    enabled: bool,
}

fn written_bases(entity: &Entity) -> &[c_int] {
    if entity.base_count == 0 {
        return &[];
    }
    // SAFETY: Each entity borrows the immutable base array owned by the index.
    unsafe { slice::from_raw_parts(entity.bases, entity.base_count as usize) }
}

fn supertypes(
    entities: &[Entity],
    start: c_int,
    output: &mut [c_int],
) -> (usize, bool) {
    let interface = entities[start as usize].kind == b'i';
    let (mut current, mut cursor, mut count) = (start, 0, 0);
    loop {
        let twin = entities[current as usize].twin;
        for id in [current, twin].into_iter().filter(|id| *id >= 0) {
            for &base in written_bases(&entities[id as usize]) {
                let kind = entities[base as usize].kind;
                let eligible = if interface {
                    kind == b'i'
                } else {
                    matches!(kind, b'c' | b'r')
                };
                if !eligible || base == start || output[..count].contains(&base)
                {
                    continue;
                }
                if count == output.len() {
                    return (count, true);
                }
                output[count] = base;
                count += 1;
            }
        }
        if cursor == count {
            return (count, false);
        }
        current = output[cursor];
        cursor += 1;
    }
}

fn standard_roots(
    lookup: &Lookup,
    context: &Context,
    namespace: c_int,
    kind: u8,
    output: &mut [c_int],
) -> usize {
    let roots: &[&CStr] = match kind {
        b'e' => &[c"Enum", c"ValueType", c"Object"],
        b's' | b't' => &[c"ValueType", c"Object"],
        b'i' | b'd' => &[],
        _ => &[c"Object"],
    };
    if namespace < 0 {
        return 0;
    }
    let mut count = 0;
    for &name in roots {
        let mut found = Found::default();
        borrowed(&found);
        unsafe {
            (lookup.add_types)(
                context,
                true,
                namespace,
                ffi_output::c_str(name),
                0,
                &mut found,
            )
        };
        if found.count == 1 {
            output[count] = found.first.id;
            count += 1;
        }
    }
    count
}

#[repr(C)]
struct InheritedQuery {
    entity: c_int,
    segment: *const Segment,
    usage: *const Use,
    kind: u8,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_inherited_lookup(
    lookup: *const Lookup,
    context: *const Context,
    index: *const BindingIndex,
    input: *const InheritedQuery,
    work: unsafe extern "C" fn(u64),
    out: *mut Resolution,
) -> bool {
    // SAFETY: The caller supplies the live index even when inherited lookup is disabled.
    let index = unsafe { &*index };
    if !index.enabled {
        return false;
    }
    let name = c"System";
    let system_namespace = unsafe {
        mori_cs_doclink_find_namespace(
            index.namespace_keys,
            0,
            name.as_ptr(),
            name.count_bytes(),
        )
    };
    let bases = BaseIndex {
        entities: index.entities,
        count: index.count,
        system_namespace,
    };
    unsafe {
        mori_cs_doclink_inherited_member(
            lookup, context, &bases, input, work, out,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_inherited_member(
    lookup: *const Lookup,
    context: *const Context,
    index: *const BaseIndex,
    input: *const InheritedQuery,
    work: unsafe extern "C" fn(u64),
    out: *mut Resolution,
) -> bool {
    // SAFETY: The resolver supplies a live index, parsed segment, and result.
    let (lookup, context, index, input) =
        unsafe { (&*lookup, &*context, &*index, &*input) };
    let (segment, usage) = unsafe { (&*input.segment, &*input.usage) };
    let entities =
        unsafe { slice::from_raw_parts(index.entities, index.count as usize) };
    let mut ids = [0; MAX_SUPERS + MAX_ROOTS];
    let (mut count, more) =
        supertypes(entities, input.entity, &mut ids[..MAX_SUPERS]);
    count += standard_roots(
        lookup,
        context,
        index.system_namespace,
        entities[input.entity as usize].kind,
        &mut ids[count..],
    );
    let query = Query::new(segment, input.kind);
    for &id in &ids[..count] {
        let mut found = Found::default();
        borrowed(&found);
        unsafe {
            work(1);
            (lookup.level_entity)(context, id, borrowed(&query), &mut found);
        }
        let result = if found.count > 1 {
            Some(Resolution::ambiguous(found.why))
        } else if found.count == 1
            && found.first.kind == b'T'
            && !usage.has_params
        {
            Some(unsafe {
                (lookup.type_result)(context, found.first.id, usage.exact)
            })
        } else {
            let mut resolution = Resolution::unresolved(MISSING);
            let status = if found.count == 1 && found.first.kind == b'M' {
                borrowed(&resolution);
                unsafe {
                    (lookup.members_result)(
                        context,
                        id,
                        borrowed(&query),
                        borrowed(usage),
                        &mut resolution,
                    )
                }
            } else {
                0
            };
            if status == MEMBER_RESOLVED {
                Some(resolution)
            } else if status == MEMBER_INVISIBLE || found.invisible {
                Some(Resolution::unresolved(TEST_ONLY))
            } else {
                None
            }
        };
        if let Some(result) = result {
            unsafe { ffi_output::write(out, result) };
            return true;
        }
    }
    if more {
        unsafe { ffi_output::write(out, Resolution::unresolved(GRAPH_GAP)) };
    }
    more
}
