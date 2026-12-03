//! Equality and bounded alias resolution for native CBMType values.

use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use crate::go_eval::native::{
    TYPE_ALIAS, TYPE_BUILTIN, TYPE_CALLABLE, TYPE_CHANNEL, TYPE_CONDITIONAL,
    TYPE_INDEXED, TYPE_INFER, TYPE_INTERSECTION, TYPE_KEYOF, TYPE_LITERAL,
    TYPE_MAP, TYPE_MODULE, TYPE_NAMED, TYPE_PARAM, TYPE_POINTER, TYPE_PROTOCOL,
    TYPE_REFERENCE, TYPE_RVALUE_REF, TYPE_SLICE, TYPE_TEMPLATE, TYPE_TS_LITERAL,
    TYPE_TUPLE, TYPE_TYPEOF_QUERY, TYPE_UNION, TYPE_UNKNOWN, Type,
};

const ALIAS_HOPS: usize = 16;

unsafe fn names_equal(left: *const c_char, right: *const c_char) -> bool {
    left == right
        || (!left.is_null() && !right.is_null()
            // SAFETY: The type rows lend their NUL-terminated names.
            && unsafe { CStr::from_ptr(left) == CStr::from_ptr(right) })
}

unsafe fn positional(
    left: *const Type,
    right: *const Type,
    count: c_int,
) -> bool {
    // SAFETY: Each row lends count entries. Nonpositive counts read no entries.
    (0..count)
        .all(|i| unsafe { equal(*left.add(i as usize), *right.add(i as usize)) })
}

unsafe fn contains_all(
    left: *const Type,
    right: *const Type,
    count: c_int,
) -> bool {
    // As in C, a matching right-hand member can satisfy multiple left-hand members.
    // SAFETY: Each row lends count entries for the comparison.
    (0..count).all(|i| unsafe {
        let member = *left.add(i as usize);
        (0..count).any(|j| equal(member, *right.add(j as usize)))
    })
}

unsafe fn equal(left: Type, right: Type) -> bool {
    if ptr::eq(left, right) {
        return true;
    }
    // SAFETY: C lends both types and their payloads. Each match arm reads
    // only fields valid for the shared type tag.
    unsafe {
        let (Some(left), Some(right)) = (left.as_ref(), right.as_ref()) else {
            return false;
        };
        if left.kind != right.kind {
            return false;
        }
        let a = &left.data;
        let b = &right.data;
        match left.kind {
            TYPE_UNKNOWN => true,
            TYPE_NAMED | TYPE_BUILTIN | TYPE_PARAM | TYPE_PROTOCOL
            | TYPE_MODULE | TYPE_TYPEOF_QUERY | TYPE_INFER => {
                names_equal(a.name, b.name)
            }
            TYPE_POINTER | TYPE_SLICE | TYPE_REFERENCE | TYPE_RVALUE_REF
            | TYPE_KEYOF => equal(a.element, b.element),
            TYPE_MAP => {
                equal(a.map.key, b.map.key) && equal(a.map.value, b.map.value)
            }
            TYPE_CHANNEL => {
                a.channel.direction == b.channel.direction
                    && equal(a.channel.element, b.channel.element)
            }
            TYPE_TUPLE => {
                a.tuple.count == b.tuple.count
                    && positional(a.tuple.elems, b.tuple.elems, a.tuple.count)
            }
            TYPE_TEMPLATE => {
                names_equal(a.template.name, b.template.name)
                    && a.template.count == b.template.count
                    && positional(
                        a.template.args,
                        b.template.args,
                        a.template.count,
                    )
            }
            TYPE_ALIAS => names_equal(a.alias.name, b.alias.name),
            TYPE_UNION | TYPE_INTERSECTION => {
                a.members.count == b.members.count
                    && contains_all(
                        a.members.elems,
                        b.members.elems,
                        a.members.count,
                    )
            }
            TYPE_LITERAL => {
                equal(a.literal.base, b.literal.base)
                    && names_equal(a.literal.text, b.literal.text)
            }
            TYPE_CALLABLE => {
                a.callable.count == b.callable.count
                    && equal(a.callable.returns, b.callable.returns)
                    && positional(
                        a.callable.params,
                        b.callable.params,
                        a.callable.count,
                    )
            }
            TYPE_TS_LITERAL => {
                names_equal(a.ts_literal.tag, b.ts_literal.tag)
                    && names_equal(a.ts_literal.value, b.ts_literal.value)
            }
            TYPE_INDEXED => {
                equal(a.indexed.object, b.indexed.object)
                    && equal(a.indexed.index, b.indexed.index)
            }
            TYPE_CONDITIONAL => {
                equal(a.conditional.check, b.conditional.check)
                    && equal(a.conditional.extends, b.conditional.extends)
                    && equal(
                        a.conditional.true_branch,
                        b.conditional.true_branch,
                    )
                    && equal(
                        a.conditional.false_branch,
                        b.conditional.false_branch,
                    )
            }
            // Function, interface, struct, object-literal and mapped types use identity.
            _ => false,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_type_equal(left: Type, right: Type) -> bool {
    // SAFETY: C lends live types and their nested payloads for this comparison.
    unsafe { equal(left, right) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_type_resolve_alias(mut ty: Type) -> Type {
    // SAFETY: C lends the type and every alias target for this walk.
    unsafe {
        for _ in 0..ALIAS_HOPS {
            let Some(row) = ty.as_ref() else {
                break;
            };
            if row.kind != TYPE_ALIAS {
                break;
            }
            let underlying = row.data.alias.underlying;
            if underlying.is_null() {
                break;
            }
            ty = underlying;
        }
    }
    ty
}
