//! The comparison owns one transaction and progress handler on each store.
use super::store_compare::{self as compare, Input, Result};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr,
};

type Handle = *mut c_void;
type Text = *const c_char;
type Cancel = Option<unsafe extern "C" fn(Handle) -> bool>;
type Emit = Option<unsafe extern "C" fn(Handle, bool, *const Text) -> bool>;

#[repr(C)]
pub(crate) struct Project {
    pub(crate) generation: [u8; 128],
    pub(crate) mode: [u8; 32],
    pub(crate) nodes: i64,
    pub(crate) edges: i64,
}
#[repr(C)]
pub(crate) struct Output {
    pub(crate) base: Project,
    pub(crate) target: Project,
    pub(crate) nodes_added: u64,
    pub(crate) nodes_removed: u64,
    pub(crate) edges_added: u64,
    pub(crate) edges_removed: u64,
}
#[repr(C)]
struct Metadata {
    project: Text,
    generation: Text,
    mode: Text,
    recorded_at: Text,
    status: Text,
    ignored_stored: i32,
    ignored_total: i32,
    version: i32,
    hashes: bool,
    calls: bool,
    checkout: Text,
}
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(s: Handle) -> *mut sqlite3;
    fn cbm_store_exec(s: Handle, sql: Text) -> i32;
    fn cbm_store_get_project(s: Handle, p: Text, row: *mut [Text; 3]) -> i32;
    fn cbm_project_free_fields(row: *mut [Text; 3]);
    fn cbm_store_coverage_meta_get(
        s: Handle,
        p: Text,
        row: *mut Metadata,
    ) -> i32;
    fn cbm_store_coverage_meta_clear(row: *mut Metadata);
    fn store_set_error_sqlite(s: Handle, prefix: Text);
    fn store_set_error(s: Handle, message: Text);
    fn store_progress_acquire(
        s: Handle,
        owner: Handle,
        interval: i32,
        progress: unsafe extern "C" fn(Handle) -> i32,
        ctx: Handle,
    ) -> bool;
    fn store_progress_release(s: Handle, owner: Handle) -> bool;
}

#[cfg(feature = "native-engine-test-seams")]
mod seams {
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
    pub static BIND: AtomicI32 = AtomicI32::new(-1);
    pub static CANCEL: AtomicI32 = AtomicI32::new(-1);
    pub static PROGRESS: AtomicBool = AtomicBool::new(false);
    pub fn fires(counter: &AtomicI32) -> bool {
        counter.fetch_update(SeqCst, SeqCst, |n| {
            if n >= 0 { Some(n - 1) } else { None }
        }) == Ok(0)
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_store_compare_test_fail_bind_after(n: i32) {
        BIND.store(n, SeqCst);
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_store_compare_test_cancel_after(n: i32) {
        CANCEL.store(n, SeqCst);
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_store_compare_test_cancel_from_progress(enabled: bool) {
        PROGRESS.store(enabled, SeqCst);
    }
}
fn fail_bind() -> bool {
    #[cfg(feature = "native-engine-test-seams")]
    {
        return seams::fires(&seams::BIND);
    }
    #[cfg(not(feature = "native-engine-test-seams"))]
    false
}
fn force_progress() -> bool {
    #[cfg(feature = "native-engine-test-seams")]
    {
        return seams::PROGRESS.load(std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(not(feature = "native-engine-test-seams"))]
    false
}

struct Guard {
    cancel: Cancel,
    context: Handle,
    interrupted: Cell<bool>,
}
impl Guard {
    fn cancelled(&self) -> bool {
        #[cfg(feature = "native-engine-test-seams")]
        if seams::fires(&seams::CANCEL) {
            return true;
        }
        // SAFETY: The caller lends the callback context until both handlers are removed.
        self.cancel.is_some_and(|f| unsafe { f(self.context) })
    }
}
unsafe extern "C" fn progress(p: Handle) -> i32 {
    // SAFETY: Both connections use the same guard on this thread.
    let guard = unsafe { &*p.cast::<Guard>() };
    let cancel = force_progress() || guard.cancelled();
    guard.interrupted.set(cancel);
    i32::from(cancel)
}

unsafe fn copy(buf: &mut [u8], p: Text) {
    buf[0] = 0;
    if p.is_null() {
        return;
    }
    // SAFETY: Metadata fields remain terminated until the corresponding clear.
    let bytes = unsafe { CStr::from_ptr(p) }.to_bytes();
    let n = bytes.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&bytes[..n]);
    buf[n] = 0;
}

fn ok(status: i32) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(status) }
}

unsafe fn capture(
    store: Handle,
    input: &Input<'_>,
    out: &mut Project,
) -> Result<()> {
    let mut row = [ptr::null(); 3];
    let project = input.project.as_ptr();
    // SAFETY: The store initializes the three project strings and metadata on success.
    unsafe {
        ok(cbm_store_get_project(store, project, &mut row))?;
        if row.iter().any(|p| p.is_null()) {
            cbm_project_free_fields(&mut row);
            store_set_error(
                store,
                c"compare project allocation failed".as_ptr(),
            );
            return Err(-1);
        }
        copy(&mut out.generation, row[1]);
        copy(&mut out.mode, c"unknown".as_ptr());
        let mut meta: Metadata = std::mem::zeroed();
        let status = cbm_store_coverage_meta_get(store, project, &mut meta);
        if status == 0 {
            copy(&mut out.generation, meta.generation);
            copy(&mut out.mode, meta.mode);
            cbm_store_coverage_meta_clear(&mut meta);
        }
        cbm_project_free_fields(&mut row);
        if status != -2 {
            ok(status)?;
        }
    }
    out.nodes = input.count("SELECT count(*) FROM nodes WHERE project=?1;")?;
    out.edges = input.count("SELECT count(*) FROM edges WHERE project=?1;")?;
    Ok(())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_compare_graphs(
    base: Handle,
    bp: Text,
    target: Handle,
    tp: Text,
    limit: u64,
    cancel: Cancel,
    node: Emit,
    edge: Emit,
    context: Handle,
    out: *mut Output,
) -> i32 {
    if base.is_null()
        || target.is_null()
        || base == target
        || bp.is_null()
        || tp.is_null()
        || limit == 0
        || out.is_null()
    {
        return -1;
    }
    // SAFETY: Both caller-owned names are terminated and live until return.
    let (bp, tp) = unsafe { (CStr::from_ptr(bp), CStr::from_ptr(tp)) };
    if bp.is_empty() || tp.is_empty() {
        return -1;
    }
    // SAFETY: The output contains only integers and fixed byte buffers.
    unsafe {
        out.write_bytes(0, 1);
        crate::ffi_output::written(out, 1);
    };
    let guard = Guard {
        cancel,
        context,
        interrupted: Cell::new(false),
    };
    if guard.cancelled() {
        return -3;
    }
    let p = ptr::from_ref(&guard).cast_mut().cast();
    let interval = if force_progress() { 1 } else { 1000 };
    // SAFETY: We unregister both callbacks before the stack guard expires.
    unsafe {
        if !store_progress_acquire(base, p, interval, progress, p) {
            return -1;
        }
        if !store_progress_acquire(target, p, interval, progress, p) {
            store_progress_release(base, p);
            return -1;
        }
    }
    let mut opened = 0;
    let mut result = (|| {
        for store in [base, target] {
            // SAFETY: These independent stores are exclusively lent for comparison.
            ok(unsafe { cbm_store_exec(store, c"BEGIN;".as_ptr()) })?;
            opened += 1;
        }
        // SAFETY: The two borrowed SQLite handles outlive the cursors.
        let borrow = |s| {
            unsafe { Connection::from_handle(cbm_store_get_db(s)) }
                .map_err(|_| -1)
        };
        let a = borrow(base)?;
        let b = borrow(target)?;
        let report = |s, prefix: &CStr, sqlite| {
            // SAFETY: Each report copies the message into the corresponding store.
            unsafe {
                if sqlite {
                    store_set_error_sqlite(s, prefix.as_ptr());
                } else {
                    store_set_error(s, prefix.as_ptr());
                }
            }
        };
        let left = Input {
            db: &a,
            project: bp,
            report: &|msg, sql| report(base, msg, sql),
            fail_bind,
        };
        let right = Input {
            db: &b,
            project: tp,
            report: &|msg, sql| report(target, msg, sql),
            fail_bind,
        };
        // SAFETY: The two stores own the project strings until capture copies them.
        let output = unsafe { &mut *out };
        // SAFETY: Both inputs and their stores remain live throughout capture.
        unsafe {
            capture(base, &left, &mut output.base)?;
            capture(target, &right, &mut output.target)?;
        }
        for (x, y) in [
            (output.base.nodes, output.target.nodes),
            (output.base.edges, output.target.edges),
        ] {
            if x < 0 || y < 0 || x as u64 + y as u64 > limit {
                return Err(-4);
            }
        }
        let merge = |edges, emit: Emit| {
            compare::merge(
                &left,
                &right,
                edges,
                || guard.cancelled(),
                |added, row| {
                    let mut fields = [ptr::null(); 8];
                    for (p, v) in fields.iter_mut().zip(row) {
                        *p = crate::ffi_output::c_str(v);
                    }
                    // SAFETY: The node and edge identities consist of three and eight contiguous text pointers.
                    emit.is_none_or(|f| unsafe {
                        crate::ffi_output::rows(&fields);
                        f(context, added, fields.as_ptr())
                    })
                },
            )
        };
        (output.nodes_added, output.nodes_removed) = merge(false, node)?;
        (output.edges_added, output.edges_removed) = merge(true, edge)?;
        Ok(())
    })();
    if guard.interrupted.get() || guard.cancelled() {
        result = Err(-3);
    }
    // SAFETY: Release both progress handlers before rolling back only transactions we began.
    unsafe {
        store_progress_release(base, p);
        store_progress_release(target, p);
        for s in [base, target].into_iter().take(opened).rev() {
            if cbm_store_exec(s, c"ROLLBACK;".as_ptr()) != 0 && result.is_ok() {
                result = Err(-1);
            }
        }
        if result.is_err() {
            out.write_bytes(0, 1);
        }
    }
    result.err().unwrap_or(0)
}
