//! Build the indexes that narrow which C# using directives can supply a name.

use super::{NameScope, UsingId};
use crate::ffi_output;
use std::cmp::Ordering;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

type Allocate = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;

#[repr(C)]
struct NamesInput {
    index: *mut c_void,
    allocate: Allocate,
    row: unsafe extern "C" fn(*const c_void, c_int, c_int) -> NameScope,
    counts: [c_int; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Names {
    rows: *mut NameScope,
    count: usize,
    comparisons: u64,
}

#[repr(C)]
struct AliasId {
    name: *const c_char,
    directive: c_int,
}

#[repr(C)]
struct Directive {
    name: *const c_char,
    namespace: c_int,
    entity: c_int,
    twin: c_int,
    kind: u8,
}

#[repr(C)]
struct UsingsInput {
    index: *mut c_void,
    allocate: Allocate,
    directives: *const c_void,
    at: unsafe extern "C" fn(*const c_void, *const c_void, c_int) -> Directive,
    count: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UsingIndex {
    aliases: *mut AliasId,
    alias_count: usize,
    namespaces: *mut UsingId,
    namespace_count: usize,
    entities: *mut UsingId,
    entity_count: usize,
    ready: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Usings {
    index: UsingIndex,
    comparisons: u64,
}

fn allocate_rows<T>(
    index: *mut c_void,
    alloc: Allocate,
    count: usize,
) -> Option<*mut T> {
    if count == 0 {
        return Some(ptr::null_mut());
    }
    let bytes = count.checked_mul(size_of::<T>())?;
    // SAFETY: The caller supplies the native index's arena allocator.
    let rows = unsafe { alloc(index, bytes) }.cast::<T>();
    (!rows.is_null()).then_some(rows)
}

unsafe fn sort_rows<T>(
    rows: *mut T,
    count: usize,
    compare: impl FnMut(&T, &T) -> Ordering,
) {
    if count > 1 {
        // SAFETY: The builder has written all rows and has exclusive access to them.
        unsafe { slice::from_raw_parts_mut(rows, count) }
            .sort_unstable_by(compare);
    }
}

fn compare_names(a: *const c_char, b: *const c_char) -> Ordering {
    // SAFETY: Names and aliases are NUL-terminated in the resolver's arena.
    let (a, b) = unsafe { (CStr::from_ptr(a), CStr::from_ptr(b)) };
    a.cmp(b)
}

fn compare_scopes(a: &NameScope, b: &NameScope) -> Ordering {
    compare_names(a.name, b.name)
        .then_with(|| a.top.cmp(&b.top))
        .then_with(|| a.scope.cmp(&b.scope))
}

fn name_scopes(input: &NamesInput) -> Option<Names> {
    let count = input
        .counts
        .iter()
        .try_fold(0usize, |sum, &count| sum.checked_add(count as usize))?;
    let rows: *mut NameScope =
        allocate_rows(input.index, input.allocate, count)?;
    let mut written = 0;
    for (source, &count) in input.counts.iter().enumerate() {
        for position in 0..count {
            let row =
                unsafe { (input.row)(input.index, source as c_int, position) };
            // SAFETY: Each source row has a reserved slot in the combined table.
            unsafe { rows.add(written).write(row) };
            written += 1;
        }
    }
    let mut comparisons = written as u64;
    unsafe {
        sort_rows(rows, written, |a, b| {
            comparisons += 1;
            compare_scopes(a, b)
        })
    };
    let mut distinct = 0;
    for i in 0..written {
        // SAFETY: All ranges are within the initialized output table.
        let same = distinct > 0
            && unsafe {
                comparisons += 1;
                compare_scopes(&*rows.add(distinct - 1), &*rows.add(i)).is_eq()
            };
        if !same {
            unsafe { rows.add(distinct).write(*rows.add(i)) };
            distinct += 1;
        }
    }
    unsafe { ffi_output::written(rows, distinct) };
    Some(Names {
        rows,
        count: distinct,
        comparisons,
    })
}

fn using_index(input: &UsingsInput) -> Option<Usings> {
    let at = |id| unsafe { (input.at)(input.index, input.directives, id) };
    let (mut aliases, mut namespaces, mut entities) = (0, 0, 0usize);
    for id in 0..input.count {
        let u = at(id);
        match u.kind {
            b'a' => aliases += 1,
            b'n' if u.namespace >= 0 => namespaces += 1,
            b's' if u.entity >= 0 => {
                entities = entities.checked_add(1 + usize::from(u.twin >= 0))?
            }
            _ => {}
        }
    }
    let table = UsingIndex {
        aliases: allocate_rows(input.index, input.allocate, aliases)?,
        alias_count: aliases,
        namespaces: allocate_rows(input.index, input.allocate, namespaces)?,
        namespace_count: namespaces,
        entities: allocate_rows(input.index, input.allocate, entities)?,
        entity_count: entities,
        ready: true,
    };
    let (mut a, mut n, mut e) = (0, 0, 0);
    for id in 0..input.count {
        let u = at(id);
        // SAFETY: The first pass reserved every slot visited in the second pass.
        unsafe {
            match u.kind {
                b'a' => {
                    table.aliases.add(a).write(AliasId {
                        name: u.name,
                        directive: id,
                    });
                    a += 1;
                }
                b'n' if u.namespace >= 0 => {
                    table.namespaces.add(n).write(UsingId {
                        scope: u.namespace,
                        id,
                    });
                    n += 1;
                }
                b's' if u.entity >= 0 => {
                    table.entities.add(e).write(UsingId {
                        scope: u.entity,
                        id,
                    });
                    e += 1;
                    if u.twin >= 0 {
                        table
                            .entities
                            .add(e)
                            .write(UsingId { scope: u.twin, id });
                        e += 1;
                    }
                }
                _ => {}
            }
        }
    }
    let mut comparisons = 2 * input.count as u64;
    unsafe {
        sort_rows(table.aliases, a, |a, b| {
            comparisons += 1;
            compare_names(a.name, b.name)
                .then_with(|| a.directive.cmp(&b.directive))
        })
    };
    let mut compare = |a: &UsingId, b: &UsingId| {
        comparisons += 1;
        (a.scope, a.id).cmp(&(b.scope, b.id))
    };
    unsafe { sort_rows(table.namespaces, n, &mut compare) };
    unsafe {
        sort_rows(table.entities, e, &mut compare);
        ffi_output::written(table.aliases, a);
        ffi_output::written(table.namespaces, n);
        ffi_output::written(table.entities, e);
    }
    Some(Usings {
        index: table,
        comparisons,
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_name_scopes(
    input: *const NamesInput,
    out: *mut Names,
) -> bool {
    // SAFETY: The caller provides the live index's source data and output storage.
    let Some(result) = name_scopes(unsafe { &*input }) else {
        return false;
    };
    unsafe { ffi_output::write(out, result) };
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_build_using_index(
    input: *const UsingsInput,
    out: *mut Usings,
) -> bool {
    // SAFETY: The caller provides resolved directives in the live index and an output row.
    let Some(result) = using_index(unsafe { &*input }) else {
        return false;
    };
    unsafe { ffi_output::write(out, result) };
    true
}
