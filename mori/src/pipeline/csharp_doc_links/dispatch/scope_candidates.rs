//! Add candidates from aliases, using directives, and declarations at one scope level.

use super::super::scope::{Using, UsingIndex};
use super::{Context, Found, Lookup, NONE, Query, borrowed};
use std::ffi::{CStr, c_char, c_int};
use std::slice;

const AMBIGUOUS_TYPE: c_int = -2;
const VISIBLE_MEMBER: c_int = 1;
const INVISIBLE_MEMBER: c_int = 2;

#[repr(C)]
struct Alias {
    name: *const c_char,
    directive: c_int,
}

type Visible = unsafe extern "C" fn(*const Context, c_int) -> bool;

#[repr(C)]
struct EntityCandidates {
    lookup: *const Lookup,
    unseen_reason:
        unsafe extern "C" fn(*const Context, c_int, *const Query) -> c_int,
    named_members:
        unsafe extern "C" fn(*const Context, c_int, *const Query) -> c_int,
}

fn add_alias(
    context: &Context,
    visible: Visible,
    using: &Using,
    found: &mut Found,
) {
    if using.entity >= 0 {
        if unsafe { visible(context, using.entity) } {
            found.add(b'T', using.entity);
        } else {
            found.invisible = true;
        }
        found.joined |= using.joined;
    } else if using.entity == AMBIGUOUS_TYPE {
        found.count += 2;
    } else if using.namespace >= 0 {
        found.add(b'N', using.namespace);
    } else {
        found.add(b'X', NONE);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_add_aliases(
    context: *const Context,
    visible: Visible,
    directives: *const Using,
    count: c_int,
    index: *const UsingIndex,
    query: *const Query,
    found: *mut Found,
) -> u64 {
    // SAFETY: The caller provides the current index, query, and candidate accumulator.
    let (context, index, query, found) =
        unsafe { (&*context, index.as_ref(), &*query, &mut *found) };
    if query.arity > 0 {
        return 0;
    }
    let written = unsafe { CStr::from_ptr(query.name) };
    let mut visits = 0;
    let Some(index) = index.filter(|index| index.ready) else {
        for id in 0..count {
            if found.count > 1 {
                break;
            }
            visits += 1;
            // SAFETY: This is a valid directive ID in the current scope.
            let using = unsafe { &*directives.add(id as usize) };
            if using.kind == b'a'
                && unsafe { CStr::from_ptr(using.alias) } == written
            {
                add_alias(context, visible, using, found);
            }
        }
        return visits;
    };
    if index.alias_count == 0 {
        return 0;
    }
    // SAFETY: The caller supplies the complete alias table in name and directive order.
    let aliases = unsafe {
        slice::from_raw_parts(index.aliases.cast::<Alias>(), index.alias_count)
    };
    let (mut lo, mut hi) = (0, aliases.len());
    while lo < hi {
        visits += 1;
        let mid = lo + (hi - lo) / 2;
        if unsafe { CStr::from_ptr(aliases[mid].name) } < written {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    for alias in &aliases[lo..] {
        if found.count > 1 {
            break;
        }
        visits += 1;
        if unsafe { CStr::from_ptr(alias.name) } != written {
            break;
        }
        let using = unsafe { &*directives.add(alias.directive as usize) };
        add_alias(context, visible, using, found);
    }
    visits
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_add_using(
    lookup: *const Lookup,
    context: *const Context,
    using: *const Using,
    query: *const Query,
    known_type: bool,
    found: *mut Found,
) {
    // SAFETY: The caller provides a live directive and initialized candidates.
    let (lookup, using, query) = unsafe { (&*lookup, &*using, &*query) };
    unsafe {
        if using.kind == b'n' && using.namespace >= 0 && known_type {
            (lookup.add_types)(
                context,
                true,
                using.namespace,
                query.name,
                query.arity.max(0),
                found,
            );
        } else if using.kind == b's' && using.entity >= 0 {
            let statics = Query {
                statics: true,
                ..*query
            };
            (lookup.level_entity)(
                context,
                using.entity,
                borrowed(&statics),
                found,
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_level_entity(
    api: *const EntityCandidates,
    context: *const Context,
    entity: c_int,
    query: *const Query,
    found: *mut Found,
) {
    // SAFETY: The caller provides the live index and a writable candidate accumulator.
    let (api, query, found) = unsafe { (&*api, &*query, &mut *found) };
    let why = unsafe { (api.unseen_reason)(context, entity, query) };
    if why >= 0 {
        found.count += 2;
        found.why = why;
        return;
    }
    if query.kind == 0 {
        unsafe {
            ((*api.lookup).add_types)(
                context,
                false,
                entity,
                query.name,
                query.arity.max(0),
                found,
            )
        };
    }
    if !query.types_only {
        match unsafe { (api.named_members)(context, entity, query) } {
            VISIBLE_MEMBER => found.add(b'M', entity),
            INVISIBLE_MEMBER => found.invisible = true,
            _ => {}
        }
    }
}
