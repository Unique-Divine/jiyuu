//! Resolve one C# documentation link against the published index.

use super::super::scope::{Tables, files::File};
use super::super::units::Unit;
use super::super::{Reference, parse_reference, unparsed_keyword};
use super::{
    Context, EXTERNAL, GRAPH_GAP, LOCAL, Lookup, MISSING, NONE, UNPARSEABLE,
    borrowed,
};
use crate::ffi_output;
use crate::native_graph_buffer::Node;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use crate::rust_doc_reference::{DocLink, FILE_LINK};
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
struct SourceIndex {
    files: *const File,
    units: *const Unit,
    run_to_file: *const c_int,
    run_count: c_int,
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

impl SourceIndex {
    unsafe fn source(
        &self,
        index: *const c_void,
        run_file: c_int,
    ) -> Option<Source> {
        if run_file >= self.run_count {
            return None;
        }
        // SAFETY: The caller checked the lower bound and the map belongs to this index.
        let file_id = unsafe { *self.run_to_file.add(run_file as usize) };
        if file_id < 0 {
            return None;
        }
        // SAFETY: A mapped file ID refers to an initialized file in this index.
        let file = unsafe { self.files.add(file_id as usize) };
        Some(Source {
            context: unsafe {
                Context::at(index, file, self.units, file_id, 0, NONE)
            },
            tables: unsafe { (*file).reference_tables() },
            rejected: unsafe { (*file).rejected },
            quarantine: self.quarantine,
            quarantine_test: self.quarantine_test,
            stats: self.stats,
        })
    }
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

    unsafe fn publish(self, out: *mut Outcome) {
        // SAFETY: The resolver supplies writable output fields and owns both line bounds.
        unsafe {
            ffi_output::write(&raw mut (*out).kind, self.kind);
            ffi_output::write(&raw mut (*out).target, self.target);
            ffi_output::write(&raw mut (*out).exact, self.exact);
            ffi_output::write(&raw mut (*out).reason, self.reason);
        }
    }

    fn resolve(
        api: &ResolveApi,
        source: &Source,
        state: *mut c_void,
        link: &Link,
    ) -> Self {
        let mut reference = MaybeUninit::uninit();
        if !unsafe { parse_reference(link.raw, reference.as_mut_ptr()) } {
            return Self::unresolved(if unsafe { unparsed_keyword(link.raw) } {
                EXTERNAL
            } else {
                UNPARSEABLE
            });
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
    unsafe { resolved.publish(out) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_resolve_run_link(
    api: *const ResolveApi,
    index: *const c_void,
    view: unsafe extern "C" fn(*const c_void) -> SourceIndex,
    state: *mut c_void,
    run_file: c_int,
    link: *const DocLink,
    out: *mut Outcome,
) {
    let mut binding = Binding::unresolved(MISSING);
    // SAFETY: A mapped run file has a live link, lookup table and source index.
    if !index.is_null()
        && run_file >= 0
        && let Some(source) = unsafe { view(index).source(index, run_file) }
    {
        let link = unsafe { &*link };
        let request = Link {
            raw: link.raw,
            line: link.def_line,
            file_doc: link.flags & FILE_LINK != 0,
        };
        binding = Binding::resolve(unsafe { &*api }, &source, state, &request);
    }
    unsafe { binding.publish(out) };
}
