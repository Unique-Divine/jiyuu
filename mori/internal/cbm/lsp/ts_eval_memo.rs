//! Arena-backed expression types keyed by Tree-sitter node identity.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};

use crate::go_eval::native::Type;
use crate::native_type_registry::{Arena, cbm_arena_alloc};

const FIRST_CAPACITY: u32 = 1024;

#[repr(C)]
pub(crate) struct EvalMemo {
    keys: *mut *const c_void,
    values: *mut Type,
    capacity: u32,
    count: u32,
}

/// The caller lends a live arena. Returns null on allocation failure.
unsafe fn allocate<T>(arena: *mut Arena, count: u32) -> *mut T {
    let Some(bytes) = (count as usize).checked_mul(size_of::<T>()) else {
        return null_mut();
    };
    // SAFETY: The native arena remains live until the file pass ends.
    unsafe { cbm_arena_alloc(arena, bytes).cast() }
}

impl EvalMemo {
    /// The caller lends a live arena for the lifetime of the resulting table.
    unsafe fn with_capacity(arena: *mut Arena, capacity: u32) -> Option<Self> {
        // SAFETY: Both arrays use the file's live arena.
        let keys: *mut *const c_void = unsafe { allocate(arena, capacity) };
        let values: *mut Type = unsafe { allocate(arena, capacity) };
        if keys.is_null() || values.is_null() {
            return None;
        }
        // SAFETY: Each key slot is writable and null denotes an empty slot.
        unsafe { keys.write_bytes(0, capacity as usize) };
        Some(Self {
            keys,
            values,
            capacity,
            count: 0,
        })
    }

    fn slot(&self, id: *const c_void) -> usize {
        let mut hash = id.addr() as u64;
        hash ^= hash >> 33;
        hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
        hash ^= hash >> 33;
        let mask = self.capacity as usize - 1;
        let mut index = (hash as u32 as usize) & mask;
        loop {
            // SAFETY: The power-of-two mask bounds the initialized key slot.
            let key = unsafe { self.keys.add(index).read() };
            if key.is_null() || key == id {
                return index;
            }
            index = (index + 1) & mask;
        }
    }

    fn insert(&mut self, key: *const c_void, value: Type) {
        let slot = self.slot(key);
        // SAFETY: Slot calculation is bounded by both arrays. Each value
        // is initialized before another lookup observes its key.
        unsafe {
            if self.keys.add(slot).read().is_null() {
                self.keys.add(slot).write(key);
                self.values.add(slot).write(value);
                self.count += 1;
            }
        }
    }

    /// The caller lends the same live arena used to allocate this table.
    unsafe fn grow(&mut self, arena: *mut Arena) -> bool {
        // SAFETY: The new arrays borrow the same live arena as the old arrays.
        let Some(mut bigger) = (unsafe {
            Self::with_capacity(arena, self.capacity.wrapping_mul(2))
        }) else {
            return false;
        };
        for index in 0..self.capacity as usize {
            // SAFETY: The traversal is bounded. A non-null key has a written value.
            let key = unsafe { self.keys.add(index).read() };
            if !key.is_null() {
                bigger.insert(key, unsafe { self.values.add(index).read() });
            }
        }
        bigger.count = self.count;
        *self = bigger;
        true
    }
}

/// # Safety
/// Non-null `memo` must be a live table in the resolver's arena.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_ts_memo_get(
    memo: *const EvalMemo,
    id: *const c_void,
) -> Type {
    // SAFETY: The caller lends a live table or passes null before the first store.
    let Some(memo) = (unsafe { memo.as_ref() }) else {
        return null();
    };
    let slot = memo.slot(id);
    // SAFETY: The slot is bounded and its value is written for occupied keys.
    unsafe {
        if memo.keys.add(slot).read().is_null() {
            null()
        } else {
            memo.values.add(slot).read()
        }
    }
}

/// # Safety
/// The caller lends the live arena and the resolver's initialized, writable
/// memo pointer. Keys identify nodes and values borrow arena types.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_ts_memo_put(
    arena: *mut Arena,
    memo: *mut *mut EvalMemo,
    id: *const c_void,
    ty: Type,
) {
    // SAFETY: The resolver lends exclusive access to the pointer and table.
    let table = unsafe { &mut *memo };
    if table.is_null() {
        // SAFETY: The caller lends the arena for the file pass.
        let ptr: *mut EvalMemo = unsafe { allocate(arena, 1) };
        if ptr.is_null() {
            return;
        }
        // SAFETY: The initial arrays also borrow the file's live arena.
        let Some(initial) =
            (unsafe { EvalMemo::with_capacity(arena, FIRST_CAPACITY) })
        else {
            return;
        };
        // SAFETY: The arena allocated writable storage for one table.
        unsafe { ptr.write(initial) };
        *table = ptr;
    }
    // SAFETY: This is either the initialized table above or the one lent by C.
    let table = unsafe { &mut **table };
    if table.count.wrapping_mul(10) >= table.capacity.wrapping_mul(7)
        // SAFETY: The existing and replacement arrays use the caller's arena.
        && !unsafe { table.grow(arena) }
    {
        return;
    }
    table.insert(id, ty);
}
