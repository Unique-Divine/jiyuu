//! First local function registrations used by the TypeScript signature passes.

use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::mem::size_of;
use std::ptr::null_mut;

type Row = *mut c_void;
type Allocate = unsafe extern "C" fn(usize) -> *mut c_void;

#[repr(C)]
struct SignatureIndex {
    slots: *mut Row,
    capacity: usize,
}

struct Rows {
    start: Row,
    stride: usize,
    work: *mut c_ulong,
}

impl Rows {
    fn record_work(&self) {
        // SAFETY: The optional work counter is exclusively borrowed per call.
        if let Some(work) = unsafe { self.work.as_mut() } {
            *work = work.wrapping_add(1);
        }
    }

    fn row(&self, index: usize) -> Row {
        // SAFETY: The caller lends count rows and iteration never passes count.
        unsafe { self.start.byte_add(index * self.stride) }
    }

    fn name(&self, row: Row) -> Option<&CStr> {
        // SAFETY: The first native function field is its qualified name.
        let name = unsafe { row.cast::<*const c_char>().read() };
        (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) })
    }

    fn slot(&self, index: &SignatureIndex, name: &CStr) -> *mut Row {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for &byte in name.to_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let mask = index.capacity - 1;
        let mut position = hash as usize & mask;
        loop {
            self.record_work();
            // SAFETY: The mask bounds the slot. The index holds live, unmoved rows.
            let slot = unsafe { index.slots.add(position) };
            let row = unsafe { slot.read() };
            if row.is_null() || self.name(row) == Some(name) {
                return slot;
            }
            position = (position + 1) & mask;
        }
    }
}

/// # Safety
/// C lends live registry rows with a qualified-name pointer at offset zero,
/// an optional writable work counter, and a tracked allocator. C frees the
/// resulting slots after both signature passes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_signature_index(
    start: Row,
    count: c_int,
    stride: usize,
    work: *mut c_ulong,
    allocate: Allocate,
) -> SignatureIndex {
    let empty = SignatureIndex {
        slots: null_mut(),
        capacity: 0,
    };
    if count <= 0 {
        return empty;
    }
    let count = count as usize;
    let Some(capacity) = count
        .checked_mul(2)
        .map(|n| n.max(16))
        .and_then(usize::checked_next_power_of_two)
    else {
        return empty;
    };
    let Some(bytes) = capacity.checked_mul(size_of::<Row>()) else {
        return empty;
    };
    // SAFETY: C supplies the tracked allocator and keeps the returned block alive.
    let slots = unsafe { allocate(bytes).cast::<Row>() };
    if slots.is_null() {
        return empty;
    }
    // SAFETY: All slots are writable and null represents an empty slot.
    unsafe { slots.write_bytes(0, capacity) };
    let index = SignatureIndex { slots, capacity };
    let rows = Rows {
        start,
        stride,
        work,
    };
    for i in 0..count {
        rows.record_work();
        let row = rows.row(i);
        if let Some(name) = rows.name(row) {
            let slot = rows.slot(&index, name);
            // SAFETY: This slot belongs to the freshly initialized index.
            unsafe {
                if slot.read().is_null() {
                    slot.write(row);
                }
            }
        }
    }
    index
}

/// # Safety
/// The rows and index must still correspond and outlive this lookup. A
/// non-null name borrows a C string and a non-null counter is writable.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_signature_func(
    start: Row,
    count: c_int,
    stride: usize,
    work: *mut c_ulong,
    index: &SignatureIndex,
    name: *const c_char,
) -> Row {
    if name.is_null() {
        return null_mut();
    }
    // SAFETY: The caller lends a NUL-terminated lookup name.
    let name = unsafe { CStr::from_ptr(name) };
    let rows = Rows {
        start,
        stride,
        work,
    };
    if !index.slots.is_null() {
        // SAFETY: The slot belongs to the live index and holds null or a live row.
        return unsafe { rows.slot(index, name).read() };
    }
    for i in 0..count.max(0) as usize {
        rows.record_work();
        let row = rows.row(i);
        if rows.name(row) == Some(name) {
            return row;
        }
    }
    null_mut()
}
