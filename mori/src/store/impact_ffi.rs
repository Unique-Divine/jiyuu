//! The native caller keeps the store and optional read scope alive until close.
use super::store_impact::{Policy, Result, Walk};
use crate::mcp_impact_graph::{Hit, WalkPolicy};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr, slice,
};

type Handle = *mut c_void;
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_read_scope_check(scope: Handle) -> i32;
    fn cbm_store_read_scope_fail(scope: Handle, status: i32) -> i32;
    fn cbm_store_read_scope_store(scope: Handle) -> Handle;
    fn cbm_store_get_db(store: Handle) -> *mut sqlite3;
}

#[derive(Clone, Copy)]
struct Scope(Handle);
impl Scope {
    fn check(self) -> Result<()> {
        // SAFETY: A non-null scope is borrowed for the lifetime of the walk.
        if self.0.is_null() || unsafe { cbm_store_read_scope_check(self.0) } == 0
        {
            Ok(())
        } else {
            Err(())
        }
    }
    fn fail(self) -> i32 {
        if self.0.is_null() {
            return -1;
        }
        // SAFETY: The scope latches its first failure, including cancellation.
        unsafe { cbm_store_read_scope_fail(self.0, -1) }
    }
}
struct Native {
    scope: Scope,
    walk: Walk,
    hits: Vec<Hit>,
    status: i32,
}

unsafe fn copy_string(p: *const c_char) -> Result<CString> {
    if p.is_null() {
        return Err(());
    }
    // SAFETY: The policy supplies terminated strings until open returns.
    let text = unsafe { CStr::from_ptr(p) };
    if text.is_empty() {
        return Err(());
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(text.to_bytes_with_nul().len())
        .map_err(|_| ())?;
    buf.extend_from_slice(text.to_bytes_with_nul());
    CString::from_vec_with_nul(buf).map_err(|_| ())
}

unsafe fn create(
    store: Handle,
    scope: Scope,
    p: *const WalkPolicy,
) -> Result<Native> {
    scope.check()?;
    // SAFETY: Caller lends its policy and store for this call.
    let policy = unsafe { p.as_ref() }.ok_or(())?;
    if store.is_null()
        || policy.edge_types.is_null()
        || policy.edge_type_count <= 0
    {
        return Err(());
    }
    // SAFETY: Store remains open through close. Policy contains count pointers.
    let (db, project, types) = unsafe {
        (
            cbm_store_get_db(store),
            copy_string(policy.project)?,
            slice::from_raw_parts(
                policy.edge_types,
                policy.edge_type_count as usize,
            ),
        )
    };
    if db.is_null() {
        return Err(());
    }
    let mut edges = Vec::new();
    edges.try_reserve_exact(types.len()).map_err(|_| ())?;
    for &edge in types {
        scope.check()?;
        // SAFETY: Each policy entry is a string borrowed until open returns.
        edges.push(unsafe { copy_string(edge)? });
    }
    // SAFETY: The store owns the connection and serializes all access.
    let db = unsafe { Connection::from_handle(db) }.map_err(|_| ())?;
    let policy = Policy {
        project,
        edges,
        routes: policy.follow_routes,
        variants: policy.follow_variant_keys,
        limit: policy.max_hops,
    };
    Ok(Native {
        scope,
        walk: Walk::open(db, policy, &|| scope.check())?,
        hits: Vec::new(),
        status: 0,
    })
}

unsafe fn open(
    store: Handle,
    scope: Scope,
    p: *const WalkPolicy,
    out: *mut *mut Native,
) -> i32 {
    // SAFETY: The caller supplies a writable output when non-null.
    let Some(out) = (unsafe { out.as_mut() }) else {
        return scope.fail();
    };
    *out = ptr::null_mut();
    // SAFETY: Forward the store, scope and policy under the open contract.
    let Ok(walk) = (unsafe { create(store, scope, p) }) else {
        return scope.fail();
    };
    *out = Box::into_raw(Box::new(walk));
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_open(
    store: Handle,
    p: *const WalkPolicy,
    out: *mut *mut Native,
) -> i32 {
    // SAFETY: The caller lends the store until close.
    unsafe { open(store, Scope(ptr::null_mut()), p, out) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_open_scoped(
    scope: Handle,
    p: *const WalkPolicy,
    out: *mut *mut Native,
) -> i32 {
    // SAFETY: The caller lends the scope and underlying store until close.
    unsafe {
        let store = if scope.is_null() {
            ptr::null_mut()
        } else {
            cbm_store_read_scope_store(scope)
        };
        open(store, Scope(scope), p, out)
    }
}

impl Native {
    fn update(&mut self, ids: &[i64], sinks: bool) -> Result<()> {
        let check = || self.scope.check();
        check()?;
        if sinks {
            return self.walk.sinks(ids, &check);
        }
        self.walk.run(ids, &check)?;
        self.hits.clear();
        self.hits
            .try_reserve(self.walk.visits.len())
            .map_err(|_| ())?;
        for v in &self.walk.visits {
            check()?;
            self.hits.push(Hit {
                id: v.id,
                hop: v.hop,
                via_id: v.parent,
                via_edge: v.edge.map_or(ptr::null(), |rank| {
                    crate::ffi_output::c_str(self.walk.policy.edge(rank))
                }),
                qualified_name: crate::ffi_output::c_str(&v.name),
                label: crate::ffi_output::c_str(&v.label),
            });
        }
        crate::ffi_output::rows(&self.hits);
        check()
    }

    fn visible(&self) -> bool {
        self.status == 0 && self.scope.check().is_ok()
    }
}

unsafe fn update(
    w: *mut Native,
    ids: *const i64,
    count: i32,
    sinks: bool,
) -> i32 {
    // SAFETY: Open returned the exclusive walk handle. No previous hit is borrowed.
    let Some(w) = (unsafe { w.as_mut() }) else {
        return -1;
    };
    if w.status != 0 {
        return w.status;
    }
    if count < 0 || (count > 0 && ids.is_null()) {
        w.status = w.scope.fail();
    } else {
        // SAFETY: The caller supplies count IDs, or null for an empty slice.
        let ids = if count == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(ids, count as usize) }
        };
        if w.update(ids, sinks).is_err() {
            w.status = w.scope.fail();
        }
    }
    w.status
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_add_sinks(
    w: *mut Native,
    ids: *const i64,
    count: i32,
) -> i32 {
    // SAFETY: Caller lends the walk and sink IDs for this call.
    unsafe { update(w, ids, count, true) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_run(
    w: *mut Native,
    ids: *const i64,
    count: i32,
) -> i32 {
    // SAFETY: Caller lends the walk and seeds for this call.
    unsafe { update(w, ids, count, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_count(w: *const Native) -> i32 {
    // SAFETY: Non-null handles are live until close.
    unsafe { w.as_ref() }
        .filter(|w| w.visible())
        .map_or(0, |w| w.hits.len() as i32)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_hits(w: *const Native) -> *const Hit {
    // SAFETY: Caller borrows the array until the next mutation or close.
    unsafe { w.as_ref() }
        .filter(|w| w.visible() && !w.hits.is_empty())
        .map_or(ptr::null(), |w| w.hits.as_ptr())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_hit(
    w: *const Native,
    id: i64,
) -> *const Hit {
    // SAFETY: Caller borrows the hit until the next mutation or close.
    unsafe { w.as_ref() }
        .filter(|w| w.visible())
        .and_then(|w| w.hits.get(w.walk.index(id)?))
        .map_or(ptr::null(), ptr::from_ref)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_reached(w: *const Native, id: i64) -> bool {
    // SAFETY: Same handle contract as the single-hit accessor.
    !unsafe { cbm_impact_walk_hit(w, id) }.is_null()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_impact_walk_close(w: *mut Native) {
    if !w.is_null() {
        // SAFETY: Open transferred this Box to the caller for one close.
        drop(unsafe { Box::from_raw(w) });
    }
}

use super::store_impact::{cbm_hop_to_risk, deduplicate, risk_label};
use super::store_rows::{EdgeInfo, Hop, Text};

#[repr(C)]
#[derive(Default)]
struct Summary {
    counts: [i32; 4],
    total: i32,
    cross_service: bool,
}

#[unsafe(no_mangle)]
extern "C" fn cbm_risk_label(level: i32) -> Text {
    crate::ffi_output::c_str(risk_label(level))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_build_impact_summary(
    hops: *const Hop,
    n: i32,
    edges: *const EdgeInfo,
    m: i32,
) -> Summary {
    let mut result = Summary::default();
    // SAFETY: Positive counts describe readable arrays. Edge types can be null.
    unsafe {
        for i in 0..n {
            let risk = cbm_hop_to_risk((*hops.add(i as usize)).hop);
            result.counts[risk as usize] += 1;
            result.total += 1;
        }
        for i in 0..m {
            let kind = (*edges.add(i as usize)).kind;
            if !kind.is_null()
                && matches!(
                    CStr::from_ptr(kind).to_bytes(),
                    b"HTTP_CALLS" | b"ASYNC_CALLS"
                )
            {
                result.cross_service = true;
                break;
            }
        }
    }
    result
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_deduplicate_hops(
    hops: *const Hop,
    n: i32,
    out: *mut *mut Hop,
    count: *mut i32,
) -> i32 {
    // SAFETY: The caller owns both outputs and lends n rows. Only the copied array
    // is freed by C. Its node strings remain borrowed from the traversal.
    unsafe {
        *out = ptr::null_mut();
        *count = 0;
        if n == 0 {
            return 0;
        }
        if n < 0 || hops.is_null() {
            return -1;
        }
        let Ok(unique) = deduplicate(slice::from_raw_parts(hops, n as usize))
        else {
            return -1;
        };
        let data = libc::calloc(unique.len(), size_of::<Hop>()).cast::<Hop>();
        if data.is_null() {
            return -1;
        }
        ptr::copy_nonoverlapping(unique.as_ptr(), data, unique.len());
        crate::ffi_output::written(data, unique.len());
        crate::ffi_output::write(out, data);
        crate::ffi_output::write(count, unique.len() as i32);
    }
    0
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "impact_test.rs"]
mod store_impact;
