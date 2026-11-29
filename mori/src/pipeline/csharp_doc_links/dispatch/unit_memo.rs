//! Share a unit's ordered using candidates across its resolving workers.

use super::using_memo::{KEY_CAPACITY, write_query_key};
use super::{Context, Found, Query};
use crate::ffi_output;
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get, cbm_ht_set,
};
use std::ffi::{CStr, c_int, c_void};
use std::ptr;
use std::sync::{Mutex, OnceLock};

const MEMORY_OTHER: c_int = 0;

unsafe extern "C" {
    fn cbm_alloc(class: c_int, bytes: usize) -> *mut c_void;
    fn cbm_free(class: c_int, allocation: *mut c_void);
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Active {
    ids: *mut c_int,
    count: c_int,
    capacity: c_int,
    failed: bool,
}

impl Active {
    pub(super) fn push(&mut self, id: c_int) {
        if self.count == self.capacity {
            let capacity = if self.capacity == 0 {
                16
            } else {
                self.capacity * 2
            };
            let bytes = capacity as usize * size_of::<c_int>();
            let grown =
                unsafe { cbm_alloc(MEMORY_OTHER, bytes) }.cast::<c_int>();
            if grown.is_null() {
                self.failed = true;
                return;
            }
            // SAFETY: The old buffer holds count values, and the new one
            // has room for those values and the directive being recorded.
            unsafe {
                if self.count > 0 {
                    ptr::copy_nonoverlapping(
                        self.ids,
                        grown,
                        self.count as usize,
                    );
                    ffi_output::written(grown, self.count as usize);
                }
                cbm_free(MEMORY_OTHER, self.ids.cast());
            }
            self.ids = grown;
            self.capacity = capacity;
        }
        unsafe { ffi_output::write(self.ids.add(self.count as usize), id) };
        self.count += 1;
    }
}

struct Memo {
    inner: Mutex<Slots>,
}

#[derive(Default)]
struct Slots {
    keys: *mut HashTable,
    head: *mut Step,
    off: bool,
}

struct Step {
    next: *mut Step,
    result: OnceLock<Option<Candidates>>,
}

struct Candidates {
    ids: *mut c_int,
    count: c_int,
}

// SAFETY: The recorder transfers the native array into the step. The array
// becomes immutable before any other worker sees it and outlives all lookups.
unsafe impl Send for Candidates {}
unsafe impl Sync for Candidates {}

// SAFETY: The mutex protects the native table and list of slots. Published
// slots stay live until all index workers have finished.
unsafe impl Send for Slots {}

impl Drop for Candidates {
    fn drop(&mut self) {
        unsafe { cbm_free(MEMORY_OTHER, self.ids.cast()) };
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        // SAFETY: The index is destroyed after the last resolve worker.
        unsafe {
            cbm_ht_free(self.keys);
            let mut next = self.head;
            while !next.is_null() {
                let step = next;
                next = (*step).next;
                step.drop_in_place();
                cbm_free(MEMORY_OTHER, step.cast());
            }
        }
    }
}

impl Slots {
    fn entry(&mut self, key: &CStr) -> Option<(*const Step, bool)> {
        if self.off {
            return None;
        }
        // SAFETY: We hold the memo's exclusive slot lock. Each key is stored
        // after its step in the same native allocation.
        unsafe {
            if self.keys.is_null() {
                self.keys = cbm_ht_create(64);
                if self.keys.is_null() {
                    self.off = true;
                    return None;
                }
            }
            let hit = cbm_ht_get(self.keys, key.as_ptr()).cast::<Step>();
            if !hit.is_null() {
                return Some((hit, false));
            }
            let bytes = key.to_bytes_with_nul();
            let step = cbm_alloc(MEMORY_OTHER, size_of::<Step>() + bytes.len())
                .cast::<Step>();
            if step.is_null() {
                self.off = true;
                return None;
            }
            step.write(Step {
                next: self.head,
                result: OnceLock::new(),
            });
            self.head = step;
            let stored_key = step.add(1).cast::<u8>();
            ptr::copy_nonoverlapping(bytes.as_ptr(), stored_key, bytes.len());
            ffi_output::written(stored_key, bytes.len());
            cbm_ht_set(self.keys, stored_key.cast(), step.cast());
            if cbm_ht_get(self.keys, stored_key.cast()) != step.cast() {
                self.off = true;
                return None;
            }
            Some((step, true))
        }
    }
}

#[repr(C)]
struct UnitApi {
    prescreen: unsafe extern "C" fn(
        *const Context,
        *const c_void,
        *const Query,
        *mut bool,
    ) -> bool,
    scan: unsafe extern "C" fn(
        *const Context,
        *const c_void,
        *const Query,
        *mut Found,
        *mut Active,
    ),
    add: unsafe extern "C" fn(
        *const Context,
        *const c_void,
        c_int,
        *const Query,
        bool,
        *mut Found,
    ),
    work: unsafe extern "C" fn(u64),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_unit_memo_new() -> *mut c_void {
    // SAFETY: The native allocator returns aligned storage or NULL.
    let memo =
        unsafe { cbm_alloc(MEMORY_OTHER, size_of::<Memo>()) }.cast::<Memo>();
    if !memo.is_null() {
        unsafe {
            memo.write(Memo {
                inner: Mutex::new(Slots::default()),
            })
        };
    }
    memo.cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_unit_memo_free(memo: *mut c_void) {
    // SAFETY: The index owns this memo and all its workers have stopped.
    if !memo.is_null() {
        unsafe {
            memo.cast::<Memo>().drop_in_place();
            cbm_free(MEMORY_OTHER, memo);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_unit_using_step(
    api: *const UnitApi,
    context: *const Context,
    unit: *const c_void,
    memo: *const c_void,
    query: *const Query,
    found: *mut Found,
) {
    // SAFETY: The lookup borrows the live index, query, and caller's result.
    let (api, memo) = unsafe { (&*api, memo.cast::<Memo>().as_ref()) };
    let mut known_type = false;
    unsafe { ffi_output::written(&raw const known_type, 1) };
    if !unsafe { (api.prescreen)(context, unit, query, &mut known_type) } {
        return;
    }

    let mut key = [0; KEY_CAPACITY];
    let slot = memo.and_then(|memo| {
        write_query_key(&mut key, unsafe { &*context }, unsafe { &*query })?;
        unsafe {
            ffi_output::written(key.as_ptr(), key.len());
            (api.work)(1);
        }
        let key = CStr::from_bytes_until_nul(&key).ok()?;
        memo.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
    });
    if let Some((step, mine)) = slot {
        // SAFETY: Slots are never removed while a worker holds the index.
        let step = unsafe { &*step };
        if mine {
            let mut active = Active::default();
            let mut alone = Found::default();
            unsafe {
                ffi_output::written(&raw const active, 1);
                ffi_output::written(&raw const alone, 1);
                (api.scan)(context, unit, query, &mut alone, &mut active);
            }
            let result = if active.failed {
                unsafe { cbm_free(MEMORY_OTHER, active.ids.cast()) };
                None
            } else {
                Some(Candidates {
                    ids: active.ids,
                    count: active.count,
                })
            };
            let _ = step.result.set(result);
        }
        if let Some(candidates) = step.result.wait() {
            for index in 0..candidates.count as usize {
                if unsafe { (*found).count } > 1 {
                    break;
                }
                let id = unsafe { *candidates.ids.add(index) };
                unsafe {
                    (api.add)(context, unit, id, query, known_type, found)
                };
            }
            return;
        }
    }
    unsafe { (api.scan)(context, unit, query, found, ptr::null_mut()) };
}
