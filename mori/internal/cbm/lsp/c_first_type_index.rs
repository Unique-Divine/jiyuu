//! Index the first registered type for each qualified name in a C or C++ file.

use std::ffi::{CStr, c_char, c_int};

use crate::native_type_registry::{Arena, cbm_arena_alloc};

#[repr(C)]
struct FirstTypeIndex {
    names: *mut *const c_char,
    first: *mut c_int,
    capacity: c_int,
    count: c_int,
}

impl FirstTypeIndex {
    /// The caller lends the scratch arena and a positive power-of-two capacity.
    unsafe fn allocate(arena: *mut Arena, capacity: c_int) -> Option<Self> {
        let len = capacity as usize;
        let name_bytes = len.checked_mul(size_of::<*const c_char>())?;
        let index_bytes = len.checked_mul(size_of::<c_int>())?;
        // SAFETY: Both arrays are separately allocated in the live arena.
        // An index is initialized before its corresponding name is stored.
        unsafe {
            let names =
                cbm_arena_alloc(arena, name_bytes).cast::<*const c_char>();
            let first = cbm_arena_alloc(arena, index_bytes).cast::<c_int>();
            if names.is_null() || first.is_null() {
                return None;
            }
            names.write_bytes(0, len);
            Some(Self {
                names,
                first,
                capacity,
                count: 0,
            })
        }
    }

    /// The live index has an empty slot. A non-null work pointer lends C's counter.
    unsafe fn slot(&self, name: &CStr, work: *mut u64) -> usize {
        let hash = name
            .to_bytes()
            .iter()
            .fold(2_166_136_261_u32, |hash, &byte| {
                (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
            });
        let mask = self.capacity as usize - 1;
        let mut slot = hash as usize & mask;
        // SAFETY: The mask bounds the probe. Occupied entries borrow live names.
        unsafe {
            loop {
                let other = self.names.add(slot).read();
                // `strcmp` stops at the first byte that differs.
                if other.is_null()
                    || libc::strcmp(other, name.as_ptr()) == 0
                {
                    return slot;
                }
                if let Some(work) = work.as_mut() {
                    *work = work.wrapping_add(1);
                }
                slot = (slot + 1) & mask;
            }
        }
    }

    /// Store a live name and its index in an empty slot.
    unsafe fn store(&mut self, slot: usize, name: *const c_char, index: c_int) {
        // SAFETY: Both allocations cover the slot.
        unsafe {
            self.first.add(slot).write(index);
            self.names.add(slot).write(name);
        }
        self.count += 1;
    }
}

/// The caller lends the scratch arena and valid capacity. Failure leaves the index intact.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_type_first_alloc(
    index: &mut FirstTypeIndex,
    arena: *mut Arena,
    capacity: c_int,
) -> bool {
    // SAFETY: C supplies the scratch arena and capacity.
    let Some(allocated) = (unsafe { FirstTypeIndex::allocate(arena, capacity) })
    else {
        return false;
    };
    *index = allocated;
    true
}

/// C lends a live index, scratch arena, name or null, and optional work counter.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_type_first_note(
    index: &mut FirstTypeIndex,
    arena: *mut Arena,
    name: *const c_char,
    row: c_int,
    work: *mut u64,
) {
    if index.capacity == 0 || name.is_null() {
        return;
    }
    // SAFETY: Occupied slots contain live names and initialized row indices.
    // Growth uses distinct arrays that live as long as the index.
    unsafe {
        if index.count >= index.capacity / 2 {
            let Some(mut grown) = index
                .capacity
                .checked_mul(2)
                .and_then(|capacity| FirstTypeIndex::allocate(arena, capacity))
            else {
                index.capacity = 0;
                return;
            };
            for slot in 0..index.capacity as usize {
                let old_name = index.names.add(slot).read();
                if !old_name.is_null() {
                    let next = grown.slot(CStr::from_ptr(old_name), work);
                    grown.store(next, old_name, index.first.add(slot).read());
                }
            }
            *index = grown;
        }
        let slot = index.slot(CStr::from_ptr(name), work);
        if index.names.add(slot).read().is_null() {
            index.store(slot, name, row);
        }
    }
}

/// C calls this with an enabled index and live name. An absent name returns -1.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_type_first_find(
    index: &FirstTypeIndex,
    name: *const c_char,
    work: *mut u64,
) -> c_int {
    // SAFETY: The enabled index has at least one empty slot. A name marks an
    // initialized row index.
    unsafe {
        let slot = index.slot(CStr::from_ptr(name), work);
        if index.names.add(slot).read().is_null() {
            -1
        } else {
            index.first.add(slot).read()
        }
    }
}
