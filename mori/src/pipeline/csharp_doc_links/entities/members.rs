//! Build the ordered C# declaration, member, and shared-part tables.

mod views;

use super::super::dispatch::declarations::Bind;
use super::super::dispatch::member_candidates::MemberRef;
use super::super::scope::{Member, Type};
use super::{Allocate, Entity, NONE, initialized};
use crate::ffi_output;
use std::cmp::Ordering;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::slice;

const TEST: u8 = 1;
const STUB: u8 = 2;
const NO_NODE: u8 = 4;
const CALLABLE: u8 = 1;
const SPECIAL: u8 = 2;

#[repr(C)]
struct Declaration {
    file: c_int,
    local: c_int,
}

#[repr(C)]
struct Source {
    types: *const Type,
    members: *const Member,
    member_count: c_int,
    reference: bool,
    test: bool,
}

impl Source {
    fn class(&self, has_node: bool) -> u8 {
        u8::from(self.reference) * STUB
            + u8::from(self.test) * TEST
            + u8::from(!has_node) * NO_NODE
    }
}

#[repr(C)]
struct Builder {
    index: *mut c_void,
    files: c_int,
    source: unsafe extern "C" fn(*const c_void, c_int) -> Source,
    allocate: Allocate,
    mark_special:
        unsafe extern "C" fn(*mut c_void, c_int, *const c_char, u8) -> bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rows<T: Copy> {
    rows: *mut T,
    count: c_int,
}

struct MemberKey {
    row: MemberRef,
    name: *const c_char,
    signature: *const c_char,
}

fn name<'a>(name: *const c_char) -> &'a CStr {
    // SAFETY: Parsed names and signatures are arena-owned C strings.
    unsafe { CStr::from_ptr(name) }
}

fn signature(signature: *const c_char) -> *const c_char {
    if signature.is_null() {
        c"".as_ptr()
    } else {
        signature
    }
}

impl MemberKey {
    fn compare(&self, other: &Self) -> Ordering {
        self.row
            .entity
            .cmp(&other.row.entity)
            .then_with(|| name(self.name).cmp(name(other.name)))
            .then_with(|| self.row.group.cmp(&other.row.group))
            .then_with(|| name(self.signature).cmp(name(other.signature)))
            .then_with(|| {
                (self.row.class, self.row.file, self.row.index).cmp(&(
                    other.row.class,
                    other.row.file,
                    other.row.index,
                ))
            })
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Extra {
    twin: c_int,
    name: *const c_char,
    arity: c_int,
    entity: c_int,
    product: bool,
}

#[repr(C)]
struct MemberQuery {
    entity: c_int,
    name: *const c_char,
    group: c_int,
    signature: *const c_char,
}

fn range<T>(rows: &[T], compare: impl Fn(&T) -> Ordering) -> (c_int, c_int) {
    let start = rows.partition_point(|row| compare(row).is_lt());
    let end = start + rows[start..].partition_point(|row| compare(row).is_eq());
    (start as c_int, end as c_int)
}

impl Extra {
    fn key(&self) -> (c_int, &CStr, c_int) {
        (self.twin, name(self.name), self.arity)
    }

    fn compare(&self, other: &Self) -> Ordering {
        self.key()
            .cmp(&other.key())
            .then_with(|| self.entity.cmp(&other.entity))
    }
}

impl Builder {
    fn file(&self, id: c_int) -> Source {
        unsafe { (self.source)(self.index, id) }
    }

    fn member(&self, row: &MemberRef) -> &Member {
        // SAFETY: The published record identifies a member of its file.
        unsafe { &*self.file(row.file).members.add(row.index as usize) }
    }

    fn reserve<T>(&self, count: usize) -> Option<*mut T> {
        let bytes = count.checked_mul(size_of::<T>())?;
        let rows = unsafe { (self.allocate)(self.index, bytes) }.cast::<T>();
        (!rows.is_null()).then_some(rows)
    }

    fn bind_types(&self, entities: &mut [Entity]) -> Option<()> {
        for entity in entities {
            let decls = unsafe {
                initialized(
                    entity.declarations.cast::<Declaration>(),
                    entity.declaration_count,
                )
            };
            let output: *mut Bind = self.reserve(decls.len())?;
            for (index, decl) in decls.iter().enumerate() {
                let file = self.file(decl.file);
                let declaration =
                    unsafe { &*file.types.add(decl.local as usize) };
                let class = file.class(!declaration.node.is_null());
                // SAFETY: The index reserves one row per initialized declaration.
                unsafe {
                    output.add(index).write(Bind {
                        file: decl.file,
                        declaration: decl.local,
                        class,
                    })
                };
            }
            if decls.len() > 1 {
                unsafe { slice::from_raw_parts_mut(output, decls.len()) }
                    .sort_unstable_by_key(|row| {
                        (row.class, row.file, row.declaration)
                    });
            }
            entity.binds = output.cast();
        }
        Some(())
    }

    fn bind_members(&self) -> Option<Rows<MemberRef>> {
        let total: usize = (0..self.files)
            .map(|file| self.file(file).member_count as usize)
            .sum();
        let mut keys = Vec::new();
        keys.try_reserve_exact(total.max(1)).ok()?;
        let rows: *mut MemberRef = self.reserve(total)?;
        for file_index in 0..self.files {
            let file = self.file(file_index);
            let members =
                unsafe { initialized(file.members, file.member_count) };
            for (index, member) in members.iter().enumerate() {
                if member.explicit {
                    continue;
                }
                let group = match member.kind {
                    b'c' => CALLABLE,
                    b'o' | b'x' => SPECIAL,
                    _ => 0,
                };
                let class = file.class(!member.node.is_null());
                let declaration =
                    unsafe { &*file.types.add(member.owner as usize) };
                let entity = declaration.entity;
                if group == SPECIAL
                    && !unsafe {
                        (self.mark_special)(
                            self.index,
                            entity,
                            member.name,
                            class,
                        )
                    }
                {
                    return None;
                }
                keys.push(MemberKey {
                    row: MemberRef {
                        entity,
                        file: file_index,
                        index: index as c_int,
                        group,
                        class,
                    },
                    name: member.name,
                    signature: signature(member.signature),
                });
            }
        }
        keys.sort_unstable_by(MemberKey::compare);
        for (index, key) in keys.iter().enumerate() {
            unsafe { rows.add(index).write(key.row) };
        }
        Some(Rows {
            rows,
            count: keys.len() as c_int,
        })
    }

    fn extras(
        &self,
        entities: &[Entity],
        members: &[MemberRef],
    ) -> Option<Rows<Extra>> {
        let all = || {
            entities
                .iter()
                .enumerate()
                .filter_map(move |(index, entity)| {
                    if entity.parent < 0
                        || !entity.has_implementation
                        || entity.twin >= 0
                    {
                        return None;
                    }
                    let twin = entities[entity.parent as usize].twin;
                    (twin >= 0).then_some(Extra {
                        twin,
                        name: entity.name,
                        arity: entity.arity,
                        entity: index as c_int,
                        product: false,
                    })
                })
                .chain(members.iter().filter_map(move |row| {
                    let twin = entities[row.entity as usize].twin;
                    if row.class & STUB != 0 || twin < 0 {
                        return None;
                    }
                    Some(Extra {
                        twin,
                        name: self.member(row).name,
                        arity: NONE,
                        entity: NONE,
                        product: row.class & TEST == 0,
                    })
                }))
        };
        let count = all().count();
        let rows: *mut Extra = self.reserve(count)?;
        for (index, row) in all().enumerate() {
            unsafe { rows.add(index).write(row) };
        }
        if count == 0 {
            return Some(Rows { rows, count: 0 });
        }
        let ordered = unsafe { slice::from_raw_parts_mut(rows, count) };
        ordered.sort_unstable_by(Extra::compare);
        let mut distinct = 0;
        for i in 0..count {
            let row = ordered[i];
            if distinct > 0
                && row.entity < 0
                && ordered[distinct - 1].entity < 0
                && ordered[distinct - 1].key() == row.key()
            {
                ordered[distinct - 1].product |= row.product;
            } else {
                ordered[distinct] = row;
                distinct += 1;
            }
        }
        Some(Rows {
            rows,
            count: distinct as c_int,
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_binds(
    builder: *const Builder,
    entities: *mut Entity,
    count: c_int,
) -> bool {
    if count == 0 {
        return true;
    }
    // SAFETY: The caller owns the live builder and exclusive entity rows.
    unsafe {
        (&*builder)
            .bind_types(slice::from_raw_parts_mut(entities, count as usize))
    }
    .is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_mrefs(
    builder: *const Builder,
    out: *mut Rows<MemberRef>,
) -> bool {
    // SAFETY: The caller supplies the live builder and room for the result.
    let Some(rows) = (unsafe { &*builder }).bind_members() else {
        return false;
    };
    unsafe { ffi_output::write(out, rows) };
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_extras(
    builder: *const Builder,
    entities: *const Entity,
    entity_count: c_int,
    members: *const MemberRef,
    member_count: c_int,
    out: *mut Rows<Extra>,
) -> bool {
    // SAFETY: All input arrays are immutable while the extra rows are built.
    let (entities, members) = unsafe {
        (
            initialized(entities, entity_count),
            initialized(members, member_count),
        )
    };
    let Some(rows) = (unsafe { &*builder }).extras(entities, members) else {
        return false;
    };
    unsafe { ffi_output::write(out, rows) };
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_member_range(
    builder: *const Builder,
    members: *const MemberRef,
    member_count: c_int,
    query: *const MemberQuery,
    end: *mut c_int,
) -> c_int {
    // SAFETY: The member table is sorted and both query strings live through the lookup.
    let (builder, query, rows) =
        unsafe { (&*builder, &*query, initialized(members, member_count)) };
    let written = name(query.name);
    let written_signature = (query.group >= 0).then(|| name(query.signature));
    let (low, high) = range(rows, |row| {
        row.entity.cmp(&query.entity).then_with(|| {
            let member = builder.member(row);
            name(member.name).cmp(written).then_with(|| {
                written_signature.map_or(Ordering::Equal, |written_signature| {
                    c_int::from(row.group).cmp(&query.group).then_with(|| {
                        name(signature(member.signature)).cmp(written_signature)
                    })
                })
            })
        })
    });
    unsafe { ffi_output::write(end, high) };
    low
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_extra_range(
    extras: *const Extra,
    extra_count: c_int,
    twin: c_int,
    written: *const c_char,
    arity: c_int,
    end: *mut c_int,
) -> c_int {
    // SAFETY: The caller supplies the sorted extra rows and a NUL-terminated lookup name.
    let rows = unsafe { initialized(extras, extra_count) };
    let key = (twin, name(written), arity);
    let (low, high) = range(rows, |row| row.key().cmp(&key));
    unsafe { ffi_output::write(end, high) };
    low
}
