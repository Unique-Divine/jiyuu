//! Hash sets for C and C++ member lookup misses and emitted field references.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null_mut;
use std::slice;

type Allocate = unsafe extern "C" fn(usize, usize) -> *mut c_void;

const INITIAL_CAPACITY: c_int = 1024;
const HASH_START: u64 = 1_469_598_103_934_665_603;
const HASH_PRIME: u64 = 1_099_511_628_211;

fn hash_bytes(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(HASH_PRIME)
    })
}

/// Both pointers lend live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_neg_memo_hash(
    ty: *const c_char,
    member: *const c_char,
) -> u64 {
    // SAFETY: The caller supplies both NUL-terminated strings.
    unsafe {
        let hash = hash_bytes(HASH_START, CStr::from_ptr(ty).to_bytes());
        let hash = hash_bytes(hash, &[0xff]);
        hash_bytes(hash, CStr::from_ptr(member).to_bytes()).max(1)
    }
}

/// All three pointers lend live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_field_ref_hash(
    caller: *const c_char,
    ty: *const c_char,
    field: *const c_char,
) -> u64 {
    let mut hash = HASH_START;
    for part in [caller, ty, field] {
        // SAFETY: All three arguments are live NUL-terminated strings.
        hash = hash_bytes(hash, unsafe { CStr::from_ptr(part) }.to_bytes());
        hash = hash_bytes(hash, &[0xff]);
    }
    hash.max(1)
}

fn slot(table: &[u64], hash: u64) -> Option<usize> {
    let mask = table.len() - 1;
    let start = hash as usize & mask;
    let mut index = start;
    loop {
        if table[index] == 0 || table[index] == hash {
            return Some(index);
        }
        index = (index + 1) & mask;
        if index == start {
            return None;
        }
    }
}

/// The table is null or lends an initialized power-of-two span of slots.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_u64_set_contains(
    table: *const u64,
    capacity: c_int,
    hash: u64,
) -> bool {
    if table.is_null() || capacity == 0 {
        return false;
    }
    // SAFETY: The caller lends the initialized table and its live extent.
    let table = unsafe { slice::from_raw_parts(table, capacity as usize) };
    hash != 0 && slot(table, hash).is_some_and(|index| table[index] == hash)
}

/// The caller lends unique state and a calloc-compatible allocator.
/// An existing table is initialized and has a power-of-two capacity.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_u64_set_insert(
    table: &mut *mut u64,
    capacity: &mut c_int,
    count: &mut c_int,
    hash: u64,
    allocate: Allocate,
) -> bool {
    // SAFETY: The allocator returns zeroed, free-compatible storage. Slices
    // borrow either the old initialized table or a distinct new allocation.
    unsafe {
        if table.is_null() {
            let slots = allocate(INITIAL_CAPACITY as usize, size_of::<u64>());
            if slots.is_null() {
                return true;
            }
            *table = slots.cast();
            *capacity = INITIAL_CAPACITY;
            *count = 0;
        } else if (i64::from(*count) + 1) * 10 >= i64::from(*capacity) * 7
            && let Some(new_capacity) = capacity.checked_mul(2)
        {
            let slots =
                allocate(new_capacity as usize, size_of::<u64>()).cast::<u64>();
            if !slots.is_null() {
                let grown =
                    slice::from_raw_parts_mut(slots, new_capacity as usize);
                let old = slice::from_raw_parts(*table, *capacity as usize);
                for &entry in old.iter().filter(|&&entry| entry != 0) {
                    let index = slot(grown, entry)
                        .expect("doubled table has space for every old entry");
                    grown[index] = entry;
                }
                libc::free((*table).cast());
                *table = slots;
                *capacity = new_capacity;
            }
        }

        let entries = slice::from_raw_parts_mut(*table, *capacity as usize);
        let Some(index) = slot(entries, hash) else {
            // As with a failed initial allocation, treat an untracked hash
            // as new so deduplication cannot suppress a resolver result.
            return true;
        };
        if entries[index] != 0 {
            return false;
        }
        entries[index] = hash;
        *count += 1;
        true
    }
}

/// The caller lends unique state and passes its owned table, or null.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_u64_set_free(
    table: &mut *mut u64,
    capacity: &mut c_int,
    count: &mut c_int,
) {
    // SAFETY: The live table came from a free-compatible allocation.
    unsafe { libc::free((*table).cast()) };
    *table = null_mut();
    *capacity = 0;
    *count = 0;
}
