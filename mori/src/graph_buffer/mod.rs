mod abi;
pub(crate) use abi::each_node;
mod dump;
mod edges;
mod graph_buffer_merge;
mod keys;
mod nodes;
mod props;
mod storage;

use crate::native_graph_buffer::{Edge, Node};
use edges::{Operations, endpoint};
use graph_buffer_merge::{IdRemap, mori_gbuf_source_wins};
use nodes::parsed_spans;
use storage::*;

use props::Span;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicI64, Ordering};

use std::ptr;
const STRING: i32 = 3;
unsafe extern "C" {
    fn cbm_alloc(class: i32, size: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
}

// SAFETY contract for these private adapters: the C buffer owns each input
// string through the call, and may represent an absent property with NULL.
unsafe fn text<'a>(p: *const c_char) -> Option<&'a CStr> {
    if p.is_null() {
        return None;
    }
    // SAFETY: callers pass a live NUL-terminated input.
    Some(unsafe { CStr::from_ptr(p) })
}
unsafe fn bytes<'a>(p: *const c_char) -> &'a [u8] {
    // SAFETY: same contract as text.
    unsafe { text(p) }.map_or(&[], CStr::to_bytes)
}
fn owned(value: Option<String>) -> *mut c_char {
    let Some(s) = value else {
        return ptr::null_mut();
    };
    // SAFETY: allocate room for the complete payload and trailing NUL.
    unsafe {
        let allocate = || cbm_alloc(STRING, s.len() + 1).cast::<u8>();
        #[cfg(all(test, feature = "c-backend"))]
        let allocate =
            || allocation_failure::inject(STRING, Some(s.len() + 1), allocate);
        let p = allocate();
        if !p.is_null() {
            ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
            *p.add(s.len()) = 0;
        }
        p.cast()
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct RawSpan {
    file: *const c_char,
    start: i32,
    end: i32,
}

unsafe fn mori_gbuf_variants(
    node: *mut Node,
    items: *const RawSpan,
    count: usize,
) {
    // SAFETY: settlement owns the live node and borrows its initialized spans.
    unsafe {
        let n = &mut *node;
        let mut spans = Vec::with_capacity(count);
        for i in 0..count {
            let s = &*items.add(i);
            let Ok(file_path) = std::str::from_utf8(bytes(s.file)) else {
                return;
            };
            spans.push(Span {
                file_path,
                start_line: s.start,
                end_line: s.end,
            });
        }
        let own = if n.start_line > 0 && props::definition(bytes(n.label)) {
            let Ok(file_path) = std::str::from_utf8(bytes(n.file_path)) else {
                return;
            };
            Some(Span {
                file_path,
                start_line: n.start_line,
                end_line: n.end_line,
            })
        } else {
            None
        };
        let out =
            owned(props::variants(bytes(n.properties_json), own, &mut spans));
        if !out.is_null() {
            cbm_free(STRING, n.properties_json.cast_mut().cast());
            n.properties_json = out;
        }
    }
}

struct DumpRows {
    project: *const c_char,
    root: *const c_char,
    next: i64,
    nodes: Array<*mut Node>,
    edges: Array<*mut Edge>,
    vectors: Array<DumpVector, SEMANTIC>,
    tokens: Array<DumpTokenVector, SEMANTIC>,
}
struct Secondary {
    labels: Index<Node>,
    names: Index<Node>,
    by_id: Array<*mut Node, INDEX>,
    sources: Index<Edge>,
    targets: Index<Edge>,
    kinds: Index<Edge>,
}
impl Default for Secondary {
    fn default() -> Self {
        Self {
            labels: Index::new(32),
            names: Index::new(256),
            by_id: Array::default(),
            sources: Index::new(256),
            targets: Index::new(256),
            kinds: Index::new(32),
        }
    }
}
struct Buffer {
    rows: DumpRows,
    shared: *mut AtomicI64,
    pool: Pool,
    primary: Table<Node>,
    secondary: Option<Secondary>,
    dedup: BufferMap<(u64, u64), *mut Edge>,
    variants: BufferMap<*const c_char, Array<RawSpan, INDEX>>,
    operations: BufferMap<i64, Operations, STRING>,
}
impl Buffer {
    fn id(&mut self) -> i64 {
        // SAFETY: shared counters outlive all workers passed to the pipeline.
        if let Some(shared) = unsafe { self.shared.as_ref() } {
            return shared.fetch_add(1, Ordering::Relaxed);
        }
        let id = self.rows.next;
        self.rows.next = id.wrapping_add(1);
        id
    }
    fn release(&mut self) {
        self.secondary = None;
        self.primary = Table::empty();
        self.dedup = BufferMap::default();
    }
    unsafe fn register(&mut self, node: *mut Node, require_id: bool) -> bool {
        // SAFETY: the primary array owns node, including its immutable qualified name.
        unsafe {
            let n = &*node;
            self.primary.set(n.qualified_name, node);
            if let Some(s) = &mut self.secondary {
                let a = &mut s.by_id;
                // Direct upserts can use the other indexes if dense growth fails.
                // A merge requires the ID slot, but still finishes registration.
                let indexed = if let Ok(id) = i32::try_from(n.id)
                    && (0..i32::MAX).contains(&id)
                    && a.reserve(id + 1, 1024)
                {
                    if id >= a.count {
                        ptr::write_bytes(
                            a.items.add(a.count as usize),
                            0,
                            (id + 1 - a.count) as usize,
                        );
                        a.count = id + 1;
                    }
                    *a.items.add(id as usize) = node;
                    true
                } else {
                    false
                };
                s.labels.add(n.label, node);
                s.names.add(n.name, node);
                if require_id && !indexed {
                    return false;
                }
            }
            self.primary.get(n.qualified_name) == node
        }
    }
}
unsafe fn free_node(n: *mut Node) {
    // SAFETY: only the node owns these three strings. Its label and path are pooled.
    unsafe {
        for p in [(*n).name, (*n).qualified_name, (*n).properties_json] {
            cbm_free(STRING, p.cast_mut().cast());
        }
        cbm_free(NODE, n.cast());
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        self.release();
        // SAFETY: no visitors remain. Every row and vector payload has a single owner.
        unsafe {
            for &n in self.rows.nodes.slice() {
                free_node(n);
            }
            for &e in self.rows.edges.slice() {
                cbm_free(EDGE, e.cast());
            }
            for v in self.rows.vectors.slice() {
                cbm_free(SEMANTIC, v.vector.cast_mut().cast());
            }
            for v in self.rows.tokens.slice() {
                cbm_free(SEMANTIC, v.vector.cast_mut().cast());
                cbm_free(SEMANTIC, v.token.cast_mut().cast());
            }
            cbm_free(STRING, self.rows.project.cast_mut().cast());
            cbm_free(STRING, self.rows.root.cast_mut().cast());
        }
    }
}
extern "C" fn account(n: usize, add: bool) {
    if n == 0 {
        return;
    }
    // SAFETY: the matching release uses the same tracked capacity.
    unsafe {
        if add {
            cbm_mem_class_add_external(INDEX, n)
        } else {
            cbm_mem_class_remove_external(INDEX, n)
        }
    }
}

unsafe fn new(
    project: *const c_char,
    root: *const c_char,
    shared: *mut AtomicI64,
    worker: bool,
) -> *mut Buffer {
    // SAFETY: copy both caller strings before returning a uniquely owned buffer.
    unsafe {
        let p = cbm_alloc(0, size_of::<Buffer>()).cast::<Buffer>();
        if p.is_null() {
            return p;
        }
        p.write(Buffer {
            rows: DumpRows {
                project: cbm_mem_strdup(
                    STRING,
                    text(project).unwrap_or(c"").as_ptr(),
                ),
                root: cbm_mem_strdup(STRING, text(root).unwrap_or(c"").as_ptr()),
                next: 1,
                nodes: Array::default(),
                edges: Array::default(),
                vectors: Array::default(),
                tokens: Array::default(),
            },
            shared,
            pool: Pool(Table::new(STRING, 1024)),
            primary: Table::new(INDEX, 256),
            secondary: (!worker).then(Secondary::default),
            dedup: BufferMap::default(),
            variants: BufferMap::default(),
            operations: BufferMap::default(),
        });
        p
    }
}

#[repr(C)]
pub(crate) struct DumpNode {
    pub(crate) id: i64,
    pub(crate) project: *const c_char,
    pub(crate) label: *const c_char,
    pub(crate) name: *const c_char,
    pub(crate) qualified_name: *const c_char,
    pub(crate) file_path: *const c_char,
    pub(crate) start_line: i32,
    pub(crate) end_line: i32,
    pub(crate) properties: *const c_char,
}

#[repr(C)]
pub(crate) struct DumpEdge {
    pub(crate) id: i64,
    pub(crate) project: *const c_char,
    pub(crate) source_id: i64,
    pub(crate) target_id: i64,
    pub(crate) kind: *const c_char,
    pub(crate) properties: *const c_char,
    pub(crate) url_path: *const c_char,
    pub(crate) local_name: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DumpVector {
    pub(crate) node_id: i64,
    pub(crate) project: *const c_char,
    pub(crate) vector: *const u8,
    pub(crate) vector_len: i32,
}

#[repr(C)]
pub(crate) struct DumpTokenVector {
    pub(crate) id: i64,
    pub(crate) project: *const c_char,
    pub(crate) token: *const c_char,
    pub(crate) vector: *const u8,
    pub(crate) vector_len: i32,
    pub(crate) idf: f32,
}

#[repr(C)]
pub(crate) struct Dump {
    pub(crate) path: *const c_char,
    pub(crate) project: *const c_char,
    pub(crate) indexed_at: *const c_char,
    pub(crate) root_path: *const c_char,
    pub(crate) nodes: *const DumpNode,
    pub(crate) node_count: i32,
    pub(crate) edges: *const DumpEdge,
    pub(crate) edge_count: i32,
    pub(crate) vectors: *const DumpVector,
    pub(crate) vector_count: i32,
    pub(crate) tokens: *const DumpTokenVector,
    pub(crate) token_count: i32,
}

// Linked library tests do not link the native runner's allocator controls.
#[cfg(all(test, feature = "c-backend"))]
mod allocation_failure {
    use std::cell::Cell;
    thread_local! {
        static NEXT: Cell<Option<(i32,Option<usize>)>> = const { Cell::new(None) };
    }
    pub(super) fn arm(class: i32, bytes: Option<usize>) {
        NEXT.set(Some((class, bytes)));
    }
    pub(super) fn fail(class: i32, bytes: Option<usize>) -> bool {
        if NEXT.get() == Some((class, bytes)) {
            NEXT.set(None);
            true
        } else {
            false
        }
    }
    pub(super) fn inject<T>(
        class: i32,
        bytes: Option<usize>,
        allocate: impl FnOnce() -> *mut T,
    ) -> *mut T {
        if fail(class, bytes) {
            std::ptr::null_mut()
        } else {
            allocate()
        }
    }
    pub(super) fn consumed() -> bool {
        NEXT.take().is_none()
    }
}
