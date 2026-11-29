//! Resolve one C# documentation link against the published index.

use super::super::scope::Tables;
use super::super::{
    Reference, mori_cs_doclink_parse_cref, mori_cs_doclink_unparsed_keyword,
};
use super::{
    Context, EXTERNAL, GRAPH_GAP, LOCAL, Lookup, MISSING, UNPARSEABLE, borrowed,
};
use crate::ffi_output;
use crate::native_graph_buffer::Node;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use std::ffi::{c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr;

const EDGE: c_int = 0;
const UNRESOLVED: c_int = 1;
const BOUND: c_int = 0;
const WHY_COUNT: c_int = 6;

#[repr(C)]
struct Source {
    context: Context,
    tables: Tables,
    rejected: bool,
    quarantine: *const HashTable,
    quarantine_test: *const HashTable,
    stats: *mut c_void,
}

#[repr(C)]
struct Link {
    raw: *const c_char,
    line: u32,
    file_doc: bool,
}

#[repr(C)]
struct Outcome {
    kind: c_int,
    target: *const Node,
    exact: bool,
    reason: c_int,
    target_first: u32,
    target_last: u32,
}

#[repr(C)]
struct ResolveApi {
    lookup: *const Lookup,
    work: unsafe extern "C" fn(u64),
    rejected: unsafe extern "C" fn(*mut c_void),
    ambiguous: unsafe extern "C" fn(*mut c_void, c_int),
}

impl Source {
    fn quarantines(&self, reference: &Reference) -> bool {
        reference.segments[..reference.segment_count as usize]
            .iter()
            .any(|segment| {
                let name = segment.name.as_ptr().cast();
                // SAFETY: These immutable name tables belong to this index.
                unsafe {
                    !cbm_ht_get(self.quarantine, name).is_null()
                        || (!self.context.product
                            && !cbm_ht_get(self.quarantine_test, name).is_null())
                }
            })
    }
}

struct Binding {
    kind: c_int,
    reason: c_int,
    target: *const Node,
    exact: bool,
}

impl Binding {
    fn unresolved(reason: c_int) -> Self {
        Self {
            kind: UNRESOLVED,
            reason,
            target: ptr::null(),
            exact: false,
        }
    }

    fn resolve(
        api: &ResolveApi,
        source: &Source,
        state: *mut c_void,
        link: &Link,
    ) -> Self {
        let mut reference = MaybeUninit::uninit();
        if !unsafe {
            mori_cs_doclink_parse_cref(link.raw, reference.as_mut_ptr())
        } {
            return Self::unresolved(
                if unsafe { mori_cs_doclink_unparsed_keyword(link.raw) } {
                    EXTERNAL
                } else {
                    UNPARSEABLE
                },
            );
        }
        // SAFETY: The parser initialized the full reference and borrows the input.
        let reference = unsafe { reference.assume_init() };
        if source.rejected {
            unsafe { (api.rejected)(source.stats) };
            return Self::unresolved(GRAPH_GAP);
        }
        let Some(location) = source.tables.location(link.line, link.file_doc)
        else {
            return Self::unresolved(GRAPH_GAP);
        };
        borrowed(&reference);
        if source.quarantines(&reference) {
            return Self::unresolved(GRAPH_GAP);
        }
        if location.checked_member {
            unsafe { (api.work)(1) };
        }
        let context = Context {
            enclosing_type: location.enclosing_type,
            member: location.generic_method,
            region: location.region,
            global: reference.global,
            memo: state,
            ..source.context
        };
        borrowed(&context);
        let result = unsafe { &*api.lookup }.resolve(&context, &reference);
        match result.status {
            LOCAL => Self {
                kind: LOCAL,
                ..Self::unresolved(MISSING)
            },
            BOUND if !result.node.is_null() => Self {
                kind: EDGE,
                reason: MISSING,
                target: result.node,
                exact: result.exact,
            },
            _ if reference.keyword && result.reason == MISSING => {
                Self::unresolved(EXTERNAL)
            }
            _ => {
                if result.reason == super::AMBIGUOUS
                    && (0..WHY_COUNT).contains(&result.why)
                {
                    unsafe { (api.ambiguous)(source.stats, result.why) };
                }
                Self::unresolved(result.reason)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_resolve_link(
    api: *const ResolveApi,
    source: *const Source,
    state: *mut c_void,
    link: *const Link,
    out: *mut Outcome,
) {
    // SAFETY: The native vtable holds the live index and the incoming link.
    let resolved = match unsafe { source.as_ref() } {
        Some(source) => unsafe {
            Binding::resolve(&*api, source, state, &*link)
        },
        None => Binding::unresolved(MISSING),
    };
    unsafe {
        ffi_output::write(&raw mut (*out).kind, resolved.kind);
        ffi_output::write(&raw mut (*out).target, resolved.target);
        ffi_output::write(&raw mut (*out).exact, resolved.exact);
        ffi_output::write(&raw mut (*out).reason, resolved.reason);
    }
}
