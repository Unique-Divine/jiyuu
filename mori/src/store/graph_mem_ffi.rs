//! Opaque graph handles pin the registry's immutable allocation until release.
use crate::{
    ffi_output::{c_str, write, written},
    store_graph_cache::cache,
    store_graph_mem::{Distance, Graph, bounds, estimate},
};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr,
};

const GRAPH_CACHE: i32 = 14;
type Text = *const c_char;
unsafe extern "C" {
    fn cbm_alloc(class: i32, n: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
    fn cbm_mem_class_add_external(class: i32, n: usize);
    fn cbm_mem_class_remove_external(class: i32, n: usize);
    fn cbm_mem_class_flush_thread();
    fn cbm_mem_budget() -> usize;
    fn cbm_mem_charged() -> usize;
    fn cbm_now_ms() -> u64;
    fn cbm_log(level: i32, msg: Text, ...);
}

#[cfg(any(
    feature = "native-engine-test-seams",
    all(test, feature = "c-backend")
))]
mod seams {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    type Clock = unsafe extern "C" fn() -> u64;
    pub static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
    pub static BYTES: AtomicUsize = AtomicUsize::new(0);
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_graph_mem_set_clock_for_testing(
        clock: Option<Clock>,
    ) {
        *CLOCK.lock().unwrap_or_else(|p| p.into_inner()) = clock;
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_graph_mem_set_cached_bytes_for_testing(bytes: usize) {
        BYTES.store(bytes, Ordering::Relaxed)
    }
}
fn now() -> u64 {
    #[cfg(any(
        feature = "native-engine-test-seams",
        all(test, feature = "c-backend")
    ))]
    if let Some(clock) = *seams::CLOCK.lock().unwrap_or_else(|p| p.into_inner())
    {
        // SAFETY: The test retains this callback until resetting the clock.
        return unsafe { clock() };
    }
    // SAFETY: The process clock has no arguments.
    unsafe { cbm_now_ms() }
}

#[derive(Default)]
pub(super) struct Charge(usize);
impl Charge {
    pub(super) fn set(&mut self, n: usize) {
        // SAFETY: Report the delta for Rust storage and publish before another
        // thread can drop the graph.
        unsafe {
            if n > self.0 {
                cbm_mem_class_add_external(GRAPH_CACHE, n - self.0)
            } else {
                cbm_mem_class_remove_external(GRAPH_CACHE, self.0 - n)
            }
            self.0 = n;
            cbm_mem_class_flush_thread();
        }
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.set(0)
    }
}
fn number(n: impl ToString) -> CString {
    CString::new(n.to_string()).expect("decimal field")
}
fn log_bytes(message: &CStr, reason: &CStr, n: usize) {
    let bytes = number(n);
    // SAFETY: The log reads NUL-terminated key/value pairs until null.
    unsafe {
        cbm_log(
            1,
            c_str(message),
            c_str(c"reason"),
            c_str(reason),
            c_str(c"bytes"),
            c_str(&bytes),
            ptr::null::<c_char>(),
        )
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_graph_mem_evict_expired() {
    let t = now();
    let freed = cache().evict(Some(t));
    if freed > 0 {
        log_bytes(c"graph_mem.evict", c"idle", freed)
    }
}
#[unsafe(no_mangle)]
extern "C" fn cbm_graph_mem_drop_idle() {
    cache().evict(None);
}
#[unsafe(no_mangle)]
extern "C" fn cbm_graph_mem_cached_count() -> i32 {
    cache().count()
}
#[unsafe(no_mangle)]
extern "C" fn cbm_graph_mem_build_count() -> u64 {
    cache().builds
}
#[unsafe(no_mangle)]
extern "C" fn cbm_graph_mem_cached_bytes() -> usize {
    #[cfg(feature = "native-engine-test-seams")]
    {
        let n = seams::BYTES.load(std::sync::atomic::Ordering::Relaxed);
        if n != 0 {
            return n;
        }
    }
    cache().bytes()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_graph_mem_acquire(
    db: *mut sqlite3,
    path: Text,
    version: Text,
) -> *const Graph {
    if db.is_null() || path.is_null() || version.is_null() {
        return ptr::null();
    }
    // SAFETY: The store holds the read transaction and both keys for the call.
    let (path, version) = unsafe {
        (
            CStr::from_ptr(path).to_bytes(),
            CStr::from_ptr(version).to_bytes(),
        )
    };
    if version.is_empty() || version.len() >= 96 {
        return ptr::null();
    }
    cbm_graph_mem_evict_expired();
    if let Some(hit) = cache().lookup(path, version) {
        return hit;
    }
    // SAFETY: Borrow the same SQLite connection without taking ownership.
    let Ok(db) = (unsafe { Connection::from_handle(db) }) else {
        return ptr::null();
    };
    let Some(limits) = bounds(&db) else {
        return ptr::null();
    };
    let Some(bytes) = estimate(limits.0, limits.1) else {
        return ptr::null();
    };
    let ticket = {
        let mut registry = cache();
        if let Some(hit) = registry.lookup(path, version) {
            return hit;
        }
        // SAFETY: The two budget getters expose process counters.
        unsafe {
            registry.reserve(path, version, bytes, cbm_mem_budget(), || {
                cbm_mem_charged()
            })
        }
    };
    let Some(ticket) = ticket else {
        log_bytes(c"graph_mem.skip", c"budget", bytes);
        return ptr::null();
    };
    // SAFETY: The monotonic clock takes no inputs.
    let started = unsafe { cbm_now_ms() };
    let mut charge = Charge(0);
    charge.set(bytes);
    let graph = Graph::build(&db, limits, path.len()).map(|mut graph| {
        charge.set(graph.bytes);
        graph.charge = Some(charge);
        let edges = number(graph.edges());
        let size = number(graph.bytes);
        // SAFETY: Strings live until this terminated list has been logged.
        unsafe {
            let elapsed = number(cbm_now_ms().saturating_sub(started));
            cbm_log(
                1,
                c_str(c"graph_mem.build"),
                c_str(c"edges"),
                c_str(&edges),
                c_str(c"bytes"),
                c_str(&size),
                c_str(c"elapsed_ms"),
                c_str(&elapsed),
                ptr::null::<c_char>(),
            )
        }
        graph
    });
    cache().publish(ticket, graph)
}
#[unsafe(no_mangle)]
extern "C" fn cbm_graph_mem_release(graph: *const Graph) {
    if !graph.is_null() {
        let t = now();
        cache().release(graph, t)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_graph_mem_type_mask(
    graph: *const Graph,
    types: *const Text,
    count: i32,
) -> u64 {
    if graph.is_null() || types.is_null() {
        return 0;
    }
    let mut mask = 0;
    // SAFETY: The held graph is immutable and the caller supplies count strings.
    unsafe {
        for i in 0..count {
            let t = *types.add(i as usize);
            if !t.is_null() {
                mask |= (*graph).bit(CStr::from_ptr(t).to_bytes())
            }
        }
    }
    mask
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_graph_mem_degree(
    graph: *const Graph,
    id: i64,
    inbound: bool,
    mask: u64,
) -> i32 {
    // SAFETY: The caller holds this layer for the duration of the read.
    unsafe { graph.as_ref() }.map_or(0, |g| g.degree(id, inbound, mask))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_graph_mem_bytes(graph: *const Graph) -> usize {
    // SAFETY: The caller holds this layer for the duration of the read.
    unsafe { graph.as_ref() }.map_or(0, |g| g.bytes)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_graph_mem_bfs(
    graph: *const Graph,
    start: i64,
    inbound: bool,
    mask: u64,
    depth: i32,
    out: *mut *mut Distance,
    count: *mut i32,
) -> bool {
    if out.is_null() || count.is_null() {
        return false;
    }
    // SAFETY: Outputs point to writable slots. The caller pins graph and
    // receives a separate memory-core allocation containing exactly n rows.
    unsafe {
        write(out, ptr::null_mut());
        write(count, 0);
        let Some(graph) = graph.as_ref() else {
            return true;
        };
        graph
            .bfs(start, inbound, mask, depth, |rows| {
                if rows.is_empty() {
                    return Some(());
                }
                let p = cbm_alloc(GRAPH_CACHE, std::mem::size_of_val(rows))
                    .cast::<Distance>();
                if p.is_null() {
                    return None;
                }
                ptr::copy_nonoverlapping(rows.as_ptr(), p, rows.len());
                written(p, rows.len());
                write(out, p);
                write(count, rows.len() as i32);
                Some(())
            })
            .is_some()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_graph_mem_hops_free(p: *mut Distance) {
    // SAFETY: Null or the unique allocation returned from cbm_graph_mem_bfs.
    unsafe { cbm_free(GRAPH_CACHE, p.cast()) }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "graph_mem_test.rs"]
mod graph_mem;
