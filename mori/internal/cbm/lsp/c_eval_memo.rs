//! Arena-backed memo for one outermost C or C++ expression evaluation.

use std::ffi::{c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::Type;

const INITIAL_CAPACITY: c_int = 64;

#[repr(C)]
struct Slot {
    node: *const c_void,
    result: Type,
}

#[repr(C)]
struct Memo {
    slots: *mut Slot,
    used: *mut c_int,
    capacity: c_int,
    count: c_int,
}

fn hash(node: *const c_void) -> u32 {
    let aligned = node.addr() >> 3;
    (aligned ^ (aligned >> 29)).wrapping_mul(2_654_435_761) as u32
}

impl Memo {
    /// The caller lends the initialized slot and used-index arrays.
    unsafe fn place(&mut self, node: *const c_void, result: Type) {
        let mask = self.capacity as usize - 1;
        let mut index = hash(node) as usize & mask;
        // SAFETY: The memo is at most half full. A zero node marks a free
        // slot and the used-index array has room for every occupied slot.
        unsafe {
            while !(*self.slots.add(index)).node.is_null() {
                index = (index + 1) & mask;
            }
            self.slots.add(index).write(Slot { node, result });
            self.used.add(self.count as usize).write(index as c_int);
        }
        self.count += 1;
    }
}

/// The caller lends the initialized slots and the indexes of all used slots.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_memo_reset(
    slots: *mut Slot,
    used: *const c_int,
    count: c_int,
) {
    // SAFETY: Each recorded index is within the live slot array.
    unsafe {
        for i in 0..count {
            let index = used.add(i as usize).read() as usize;
            (*slots.add(index)).node = null();
        }
    }
}

/// A nonzero capacity describes a live, power-of-two, initialized slot array.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_memo_lookup(
    slots: *const Slot,
    capacity: c_int,
    node: *const c_void,
) -> Type {
    if capacity == 0 {
        return null();
    }
    let mask = capacity as usize - 1;
    let mut index = hash(node) as usize & mask;
    // SAFETY: The mask bounds each access and the table has empty slots.
    unsafe {
        loop {
            let slot = &*slots.add(index);
            if slot.node.is_null() {
                return null();
            }
            if slot.node == node {
                return slot.result;
            }
            index = (index + 1) & mask;
        }
    }
}

/// The caller lends the memo, live node identity, result, and native arena
/// allocation callback. A rejected allocation leaves the old memo intact.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_eval_memo_insert(
    memo: &mut Memo,
    node: *const c_void,
    result: Type,
    context: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
) -> bool {
    if memo.count >= memo.capacity / 2 {
        let capacity = if memo.capacity == 0 {
            INITIAL_CAPACITY
        } else {
            let Some(capacity) = memo.capacity.checked_mul(2) else {
                return false;
            };
            capacity
        };
        let Some(slot_bytes) =
            (capacity as usize).checked_mul(size_of::<Slot>())
        else {
            return false;
        };
        let Some(used_bytes) =
            (capacity as usize / 2).checked_mul(size_of::<c_int>())
        else {
            return false;
        };
        // SAFETY: The allocator borrows a live context and lends aligned
        // storage. It does not modify the old slots through the callback.
        unsafe {
            let slots = allocate(context, slot_bytes).cast::<Slot>();
            if slots.is_null() {
                return false;
            }
            let used = allocate(context, used_bytes).cast::<c_int>();
            if used.is_null() {
                return false;
            }
            slots.write_bytes(0, capacity as usize);
            let mut grown = Memo {
                slots,
                used,
                capacity,
                count: 0,
            };
            for i in 0..memo.count {
                let index = memo.used.add(i as usize).read() as usize;
                let old = &*memo.slots.add(index);
                grown.place(old.node, old.result);
            }
            *memo = grown;
        }
    }
    // SAFETY: The retained or grown memo has capacity for this entry.
    unsafe { memo.place(node, result) };
    true
}
