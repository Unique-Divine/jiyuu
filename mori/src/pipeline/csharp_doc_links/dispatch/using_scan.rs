//! Prescreen and record using directives in their original lookup order.

use super::super::scope::Using;
use super::super::usings::{Operations, Postings, visit_usings};
use super::unit_memo::Active;
use super::{Context, Found, Query, borrowed};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use std::ffi::{c_int, c_void};

fn may_give(
    names: *const HashTable,
    postings: Option<&Postings>,
    count: c_int,
    query: &Query,
    known_type: &mut bool,
) -> bool {
    if count == 0 {
        return false;
    }
    // SAFETY: The lookup borrows the published type names and query.
    *known_type = !unsafe { cbm_ht_get(names, query.name) }.is_null();
    postings.is_none_or(|index| {
        index.entity_count != 0 || (*known_type && index.namespace_count != 0)
    })
}

#[repr(C)]
struct Scan {
    names: *const HashTable,
    postings: *const Postings,
    directives: *const Using,
    count: c_int,
}

type AddUsing = unsafe extern "C" fn(
    *const Context,
    *const Using,
    *const Query,
    bool,
    *mut Found,
);

struct Lookup<'a> {
    scan: &'a Scan,
    context: *const Context,
    query: *const Query,
    known_type: bool,
    found: *mut Found,
    record: Option<&'a mut Active>,
    add: AddUsing,
}

impl Lookup<'_> {
    fn visit(&mut self, id: c_int) -> bool {
        // SAFETY: Both traversal paths produce IDs within this directive table.
        let directive = unsafe { self.scan.directives.add(id as usize) };
        if let Some(record) = &mut self.record {
            let mut probe = Found::default();
            unsafe {
                ffi_output::written(&raw const probe, 1);
                (self.add)(
                    self.context,
                    directive,
                    self.query,
                    self.known_type,
                    &mut probe,
                );
            }
            if probe.count == 0
                && !probe.invisible
                && !probe.joined
                && probe.why == 0
            {
                return true;
            }
            record.push(id);
        }
        unsafe {
            (self.add)(
                self.context,
                directive,
                self.query,
                self.known_type,
                self.found,
            );
            (*self.found).count <= 1
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_usings_may_give(
    scan: *const Scan,
    query: *const Query,
    known_type: *mut bool,
) -> bool {
    // SAFETY: The native caller provides the published lookup tables and an
    // initialized output flag which is written only for a nonempty step.
    let scan = unsafe { &*scan };
    let mut known = false;
    let result = may_give(
        scan.names,
        unsafe { scan.postings.as_ref() },
        scan.count,
        unsafe { &*query },
        &mut known,
    );
    if scan.count != 0 {
        unsafe { ffi_output::write(known_type, known) };
    }
    result
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scan_usings(
    scan: *const Scan,
    ops: *const Operations,
    add: AddUsing,
    context: *const Context,
    query: *const Query,
    found: *mut Found,
    record: *mut Active,
) {
    // SAFETY: The native caller provides the published directive and posting
    // tables, a live query, and exclusive access to the result and record.
    let (scan, query, ops) = unsafe { (&*scan, &*query, &*ops) };
    let postings = unsafe { scan.postings.as_ref() };
    let mut known_type = false;
    if unsafe { (*found).count } > 1
        || !may_give(scan.names, postings, scan.count, query, &mut known_type)
    {
        return;
    }
    let mut lookup = Lookup {
        scan,
        context,
        query: borrowed(query),
        known_type,
        found,
        record: unsafe { record.as_mut() },
        add,
    };
    visit_usings(postings, query.name, scan.count, ops, |id| lookup.visit(id));
    if let Some(record) = lookup.record {
        unsafe { ffi_output::written(&raw const *record, 1) };
    }
}
