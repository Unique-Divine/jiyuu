//! Cache Python expression types and identify operands along iterative chains.

use std::alloc::Layout;
use std::ffi::{c_int, c_void};
use std::ptr;

use crate::{
    ffi_output,
    go_eval::native::Type,
    native_tree::{BorrowedNode, RawNode},
    native_type_registry::{Arena, cbm_arena_alloc},
    python_expression::unknown,
};

const INITIAL_CAPACITY: c_int = 256;
const MAX_CAPACITY: c_int = 1 << 26;

#[derive(Clone, Copy)]
#[repr(C)]
struct Entry {
    node: *const c_void,
    generation: u32,
    result: Type,
}

#[repr(C)]
struct Cache {
    entries: *mut Entry,
    count: c_int,
    capacity: c_int,
    generation: u32,
}

type Allocate = unsafe extern "C" fn(*mut c_void, usize) -> *mut Entry;

fn hash(node: *const c_void) -> usize {
    let value = node.addr() >> 3;
    (value ^ (value >> 29)).wrapping_mul(2_654_435_761) as u32 as usize
}

impl Cache {
    fn needs_growth(&self) -> bool {
        self.entries.is_null() || (self.count + 1) * 4 > self.capacity * 3
    }

    /// # Safety
    /// The cache's live table contains `capacity` initialized entries.
    unsafe fn probe(&self, node: *const c_void) -> Option<*mut Entry> {
        if self.entries.is_null() || self.capacity == 0 || node.is_null() {
            return None;
        }
        let mask = self.capacity as usize - 1;
        let mut slot = hash(node) & mask;
        for _ in 0..self.capacity {
            // SAFETY: Masking bounds each slot index to the live table.
            let entry = unsafe { self.entries.add(slot) };
            let owner = unsafe { (*entry).node };
            if owner.is_null() || owner == node {
                return Some(entry);
            }
            slot = (slot + 1) & mask;
        }
        None
    }

    /// # Safety
    /// The existing table, if any, contains `capacity` initialized entries.
    /// The allocator returns zeroed storage that lives in the file arena.
    unsafe fn grow(&mut self, context: *mut c_void, allocate: Allocate) -> bool {
        if self.capacity >= MAX_CAPACITY {
            return false;
        }
        let capacity = if self.capacity == 0 {
            INITIAL_CAPACITY
        } else {
            self.capacity * 2
        };
        let Ok(layout) = Layout::array::<Entry>(capacity as usize) else {
            return false;
        };
        // SAFETY: C allocates a zeroed table with room for all entries.
        let entries = unsafe { allocate(context, layout.size()) };
        if entries.is_null() {
            return false;
        }
        let mask = capacity as usize - 1;
        let mut kept = 0;
        // SAFETY: Both tables are initialized and arena-owned. The new table
        // has at least twice the capacity, so every old entry fits.
        unsafe {
            for i in 0..self.capacity as usize {
                let entry = self.entries.add(i).read();
                if entry.node.is_null() || entry.generation != self.generation {
                    continue;
                }
                let mut slot = hash(entry.node) & mask;
                while !(*entries.add(slot)).node.is_null() {
                    slot = (slot + 1) & mask;
                }
                entries.add(slot).write(entry);
                kept += 1;
            }
        }
        self.entries = entries;
        self.capacity = capacity;
        self.count = kept;
        true
    }
}

/// # Safety
/// C supplies a live cache and node identity for the duration of the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_eval_cache_lookup(
    cache: *const Cache,
    node: *const c_void,
) -> Type {
    // SAFETY: The caller lends the cache and its live arena table.
    unsafe {
        let cache = &*cache;
        let Some(entry) = cache.probe(node) else {
            return ptr::null();
        };
        let entry = &*entry;
        if entry.node == node && entry.generation == cache.generation {
            entry.result
        } else {
            ptr::null()
        }
    }
}

/// # Safety
/// C supplies an exclusive cache borrow and keeps the type and node live for
/// the file. The callback allocates zeroed storage from the file arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_eval_cache_insert(
    cache: *mut Cache,
    context: *mut c_void,
    allocate: Allocate,
    node: *const c_void,
    result: Type,
) -> bool {
    if node.is_null() || result.is_null() {
        return true;
    }
    // SAFETY: C lends the live table and exclusive access to its cache state.
    unsafe {
        let cache = &mut *cache;
        if cache.needs_growth() && !cache.grow(context, allocate) {
            return false;
        }
        let Some(entry) = cache.probe(node) else {
            return false;
        };
        if (*entry).node.is_null() {
            cache.count += 1;
        }
        entry.write(Entry {
            node,
            generation: cache.generation,
            result,
        });
    }
    true
}

fn attribute_receiver(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    node.field(c"attribute")?;
    node.field(c"object")
}

fn chain_operand(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    match node.kind().to_bytes() {
        b"attribute" => attribute_receiver(node),
        b"call" => {
            let callee = node.field(c"function")?;
            match callee.kind().to_bytes() {
                b"attribute" => attribute_receiver(callee),
                b"call" | b"parenthesized_expression" => Some(callee),
                _ => None,
            }
        }
        b"subscript" => node.field(c"value"),
        b"binary_operator" => node.field(c"left"),
        b"conditional_expression" => node.named_children().nth(2),
        b"parenthesized_expression" => node.named_children().next(),
        _ => None,
    }
}

/// # Safety
/// C lends a live Tree-sitter node and keeps its tree alive while using the
/// returned node.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_chain_operand(node: *const RawNode) -> RawNode {
    // SAFETY: C supplies the node and owns its live tree.
    let node = unsafe { BorrowedNode::from_root(&*node) };
    chain_operand(node).map_or(RawNode::NULL, |operand| *operand.as_raw())
}

const MEMO_FAILED: c_int = 1;
const DEPTH_EXCEEDED: c_int = 2;

#[repr(C)]
struct EvalState {
    cache: *mut Cache,
    depth: *mut c_int,
    truncations: *mut u32,
    failure: *mut c_int,
    chain: *mut *mut RawNode,
    length: *mut c_int,
    capacity: *mut c_int,
}

#[repr(C)]
struct EvalNative {
    allocate_cache: Allocate,
    evaluate: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
}

struct Evaluation<'file> {
    context: *mut c_void,
    arena: *mut Arena,
    state: &'file EvalState,
    native: &'file EvalNative,
}

impl Evaluation<'_> {
    unsafe fn failed(&self) -> bool {
        // SAFETY: The native file lends this field throughout the evaluation.
        unsafe { self.state.failure.read() != 0 }
    }

    unsafe fn cached(&self, node: RawNode) -> Type {
        // SAFETY: The cache and node identity belong to the same live file.
        unsafe { mori_py_eval_cache_lookup(self.state.cache, node.identity()) }
    }

    unsafe fn push(&self, link: RawNode) -> bool {
        // SAFETY: No evaluation callbacks occur while growing the pending chain.
        unsafe {
            let length = self.state.length.read();
            let capacity = self.state.capacity.read();
            if length == capacity {
                if capacity > c_int::MAX / 2 {
                    return false;
                }
                let capacity = if capacity == 0 { 64 } else { capacity * 2 };
                let Ok(layout) = Layout::array::<RawNode>(capacity as usize)
                else {
                    return false;
                };
                let grown: *mut RawNode =
                    cbm_arena_alloc(self.arena, layout.size()).cast();
                if grown.is_null() {
                    return false;
                }
                if length > 0 {
                    ptr::copy_nonoverlapping(
                        self.state.chain.read(),
                        grown,
                        length as usize,
                    );
                }
                ffi_output::write(self.state.chain, grown);
                ffi_output::write(self.state.capacity, capacity);
            }
            self.state.chain.read().add(length as usize).write(link);
            ffi_output::write(self.state.length, length + 1);
            true
        }
    }

    unsafe fn evaluate_node(&self, node: RawNode) -> Type {
        // SAFETY: The native file owns all state, including any updates during evaluation.
        unsafe {
            let truncated = self.state.truncations.read();
            ffi_output::write(self.state.depth, self.state.depth.read() + 1);
            let mut result = (self.native.evaluate)(self.context, &node);
            ffi_output::write(self.state.depth, self.state.depth.read() - 1);
            if result.is_null() {
                result = unknown();
            }
            if !self.failed()
                && self.state.truncations.read() == truncated
                && !mori_py_eval_cache_insert(
                    self.state.cache,
                    self.context,
                    self.native.allocate_cache,
                    node.identity(),
                    result,
                )
            {
                ffi_output::write(self.state.failure, MEMO_FAILED);
            }
            if self.failed() { unknown() } else { result }
        }
    }

    // Chain length does not count as nesting. Evaluate uncached operands
    // from the inside out, reusing the same depth for each link.
    unsafe fn evaluate_chain(&self, node: RawNode) {
        // SAFETY: The native file and its tree stay live through nested evaluations.
        unsafe {
            let base = self.state.length.read();
            let mut operand = mori_py_chain_operand(&node);
            while !operand.is_null()
                && self.cached(operand).is_null()
                && self.push(operand)
            {
                operand = mori_py_chain_operand(&operand);
            }
            for index in (base..self.state.length.read()).rev() {
                if self.failed() {
                    break;
                }
                // Evaluation callbacks can replace the arena-backed chain storage.
                let link = self.state.chain.read().add(index as usize).read();
                ffi_output::write(self.state.length, index);
                if self.cached(link).is_null() {
                    self.evaluate_node(link);
                }
            }
            ffi_output::write(self.state.length, base);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_evaluate_expression(
    context: *mut c_void,
    arena: *mut Arena,
    state: &EvalState,
    native: &EvalNative,
    node: &RawNode,
    depth_limit: c_int,
) -> Type {
    let evaluation = Evaluation {
        context,
        arena,
        state,
        native,
    };
    // SAFETY: C keeps the file, tree, callbacks and state live until evaluation returns.
    unsafe {
        if evaluation.failed() || node.is_null() {
            return unknown();
        }
        if state.depth.read() >= depth_limit {
            ffi_output::write(
                state.truncations,
                state.truncations.read().wrapping_add(1),
            );
            ffi_output::write(state.failure, DEPTH_EXCEEDED);
            return unknown();
        }
        let cached = evaluation.cached(*node);
        if !cached.is_null() {
            return cached;
        }
        evaluation.evaluate_chain(*node);
        if evaluation.failed() {
            return unknown();
        }
        evaluation.evaluate_node(*node)
    }
}
