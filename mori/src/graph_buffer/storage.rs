//! Buffer-owned storage uses the same allocator classes as the native pipeline.
use super::*;
#[cfg(not(all(test, feature = "c-backend")))]
pub(super) use crate::abi_rows::cbm_mem_strdup;
use crate::native_hash_table::*;
use std::marker::PhantomData;

pub(super) const NODE: i32 = 1;
pub(super) const EDGE: i32 = 2;
pub(super) const INDEX: i32 = 4;
pub(super) const SEMANTIC: i32 = 8;
pub(super) const ARRAY: i32 = 12;

unsafe extern "C" {
    pub(super) fn cbm_calloc(class: i32, bytes: usize) -> *mut c_void;
    fn cbm_realloc(class: i32, ptr: *mut c_void, bytes: usize) -> *mut c_void;
    pub(super) fn cbm_mem_class_add_external(class: i32, bytes: usize);
    pub(super) fn cbm_mem_class_remove_external(class: i32, bytes: usize);
    fn cbm_ht_create_in(class: i32, n: u32) -> *mut HashTable;
}

/// Bytes retained by Rust collections outside the native allocator.
#[derive(Default)]
pub(super) struct Charge<const CLASS: i32>(usize);

impl<const CLASS: i32> Charge<CLASS> {
    pub fn add(&mut self, bytes: usize) {
        self.set(self.0 + bytes);
    }

    pub fn set(&mut self, bytes: usize) {
        // SAFETY: this owner releases exactly its outstanding charge on drop.
        unsafe {
            if bytes > self.0 {
                cbm_mem_class_add_external(CLASS, bytes - self.0);
            } else if bytes < self.0 {
                cbm_mem_class_remove_external(CLASS, self.0 - bytes);
            }
        }
        self.0 = bytes;
    }
}

impl<const CLASS: i32> Drop for Charge<CLASS> {
    fn drop(&mut self) {
        self.set(0);
    }
}

pub(super) struct BufferMap<K, V, const CLASS: i32 = INDEX> {
    entries: HashMap<K, V>,
    charge: Charge<CLASS>,
}

impl<K, V, const CLASS: i32> Default for BufferMap<K, V, CLASS> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            charge: Charge::default(),
        }
    }
}

impl<K: Eq + std::hash::Hash, V, const CLASS: i32> BufferMap<K, V, CLASS> {
    pub fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    pub fn remove(&mut self, key: &K) {
        self.entries.remove(key);
    }

    pub fn drain(&mut self) -> impl Iterator<Item = (K, V)> {
        self.entries.drain()
    }

    pub fn entry(
        &mut self,
        key: K,
    ) -> std::collections::hash_map::Entry<'_, K, V> {
        // Removal can lower usable capacity without freeing buckets. Retain
        // the highest charged capacity until the table itself is dropped.
        if self.entries.len() == self.entries.capacity()
            && !self.entries.contains_key(&key)
        {
            self.entries.reserve(1);
            let bytes = self.entries.capacity() * size_of::<(K, V)>();
            if bytes > self.charge.0 {
                self.charge.set(bytes);
            }
        }
        self.entries.entry(key)
    }
}

#[repr(C)]
pub(super) struct Array<T, const CLASS: i32 = ARRAY> {
    pub items: *mut T,
    pub count: i32,
    cap: i32,
}
impl<T, const CLASS: i32> Default for Array<T, CLASS> {
    fn default() -> Self {
        Self {
            items: ptr::null_mut(),
            count: 0,
            cap: 0,
        }
    }
}
impl<T, const CLASS: i32> Array<T, CLASS> {
    pub fn slice(&self) -> &[T] {
        if self.count == 0 {
            return &[];
        }
        // SAFETY: only pushes extend count, after initializing the new slot.
        unsafe { std::slice::from_raw_parts(self.items, self.count as usize) }
    }
    pub fn slice_mut(&mut self) -> &mut [T] {
        if self.count == 0 {
            return &mut [];
        }
        // SAFETY: exclusive access to all initialized slots.
        unsafe {
            std::slice::from_raw_parts_mut(self.items, self.count as usize)
        }
    }
    pub fn reserve(&mut self, n: i32, min: i32) -> bool {
        if n <= self.cap {
            return true;
        }
        let mut cap = self.cap.max(min);
        while cap < n {
            let Some(next) = cap.checked_mul(2) else {
                return false;
            };
            cap = next;
        }
        let Some(size) = (cap as usize).checked_mul(size_of::<T>()) else {
            return false;
        };
        // SAFETY: the allocation belongs to this array and realloc preserves old slots.
        let grow = || unsafe {
            cbm_realloc(CLASS, self.items.cast(), size).cast::<T>()
        };
        #[cfg(all(test, feature = "c-backend"))]
        let grow = || allocation_failure::inject(CLASS, None, grow);
        let items = grow();
        if items.is_null() {
            return false;
        }
        self.items = items;
        self.cap = cap;
        true
    }
    pub fn push(&mut self, value: T, min: i32) -> bool {
        if self.count == i32::MAX || !self.reserve(self.count + 1, min) {
            return false;
        }
        // SAFETY: reserve provided an uninitialized slot following the live prefix.
        unsafe {
            self.items.add(self.count as usize).write(value);
        }
        self.count += 1;
        true
    }
}
impl<T, const CLASS: i32> Drop for Array<T, CLASS> {
    fn drop(&mut self) {
        // SAFETY: only plain rows and pointers use these arrays. The buffer owns pointees.
        unsafe { cbm_free(CLASS, self.items.cast()) }
    }
}

#[repr(transparent)]
pub(super) struct Table<T>(*mut HashTable, PhantomData<T>);
impl<T> Table<T> {
    pub fn empty() -> Self {
        Self(ptr::null_mut(), PhantomData)
    }
    pub fn new(class: i32, cap: u32) -> Self {
        // SAFETY: fresh table, owned until drop.
        Self(unsafe { cbm_ht_create_in(class, cap) }, PhantomData)
    }
    pub unsafe fn get(&self, key: *const c_char) -> *mut T {
        // SAFETY: keys are borrowed NUL-terminated strings, values have type T.
        unsafe { cbm_ht_get(self.0, key).cast() }
    }
    pub unsafe fn set(&mut self, key: *const c_char, value: *mut T) {
        // SAFETY: the buffer keeps both pointers live until removal.
        unsafe {
            cbm_ht_set(self.0, key, value.cast());
        }
    }
    pub unsafe fn remove(&mut self, key: *const c_char) {
        // SAFETY: the key is readable until removal returns.
        unsafe {
            cbm_ht_delete(self.0, key);
        }
    }
    pub fn len(&self) -> i32 {
        // SAFETY: table lives for this borrow.
        unsafe { cbm_ht_count(self.0) as i32 }
    }
}
impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        // SAFETY: only the table owns the native buckets.
        unsafe { cbm_ht_free(self.0) }
    }
}
pub(super) struct Pool(pub Table<c_char>);
impl Pool {
    pub unsafe fn intern(&mut self, s: *const c_char) -> *const c_char {
        // SAFETY: borrow the input only until its buffer-owned copy is registered.
        unsafe {
            let key = text(s).unwrap_or(c"{}").as_ptr();
            let found = self.0.get(key);
            if !found.is_null() {
                return found;
            }
            let copy = cbm_mem_strdup(STRING, key);
            if !copy.is_null() {
                self.0.set(copy, copy);
            }
            copy
        }
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe extern "C" fn free(
            _: *const c_char,
            p: *mut c_void,
            _: *mut c_void,
        ) {
            // SAFETY: pool keys and values share one allocation.
            unsafe { cbm_free(STRING, p) }
        }
        // SAFETY: the table drops immediately after visiting each owned value once.
        unsafe { cbm_ht_foreach(self.0.0, free, ptr::null_mut()) }
    }
}

pub(super) struct Index<T>(Table<Array<*mut T>>);
impl<T> Index<T> {
    pub fn new(cap: u32) -> Self {
        Self(Table::new(INDEX, cap))
    }
    pub unsafe fn find(&self, key: *const c_char) -> &[*mut T] {
        // SAFETY: arrays belong to this index and remain stable while borrowed.
        unsafe { self.0.get(key).as_ref() }.map_or(&[], Array::slice)
    }
    pub unsafe fn add(&mut self, key: *const c_char, value: *mut T) {
        // SAFETY: each new bucket owns a key copy and a zero-initialized array.
        unsafe {
            let mut arr = self.0.get(key);
            if arr.is_null() {
                arr = cbm_calloc(INDEX, size_of::<Array<*mut T>>()).cast();
                if arr.is_null() {
                    return;
                }
                let k = cbm_mem_strdup(INDEX, key);
                if k.is_null() {
                    cbm_free(INDEX, arr.cast());
                    return;
                }
                self.0.set(k, arr);
            }
            (*arr).push(value, 2);
        }
    }
    pub unsafe fn remove(
        &mut self,
        key: *const c_char,
        mut matches: impl FnMut(*mut T) -> bool,
    ) {
        // SAFETY: only the matching bucket changes under the exclusive borrow.
        let Some(arr) = (unsafe { self.0.get(key).as_mut() }) else {
            return;
        };
        if let Some(i) = arr.slice().iter().copied().position(&mut matches) {
            let last = arr.count as usize - 1;
            arr.slice_mut().swap(i, last);
            arr.count -= 1;
        }
    }
}
impl<T> Drop for Index<T> {
    fn drop(&mut self) {
        unsafe extern "C" fn free<T>(
            key: *const c_char,
            p: *mut c_void,
            _: *mut c_void,
        ) {
            // SAFETY: these keys and buckets were allocated together by add.
            unsafe {
                ptr::drop_in_place(p.cast::<Array<*mut T>>());
                cbm_free(INDEX, p);
                cbm_free(INDEX, key.cast_mut().cast());
            }
        }
        // SAFETY: no lookup follows this final walk.
        unsafe { cbm_ht_foreach(self.0.0, free::<T>, ptr::null_mut()) }
    }
}

#[cfg(all(test, feature = "c-backend"))]
pub(super) unsafe fn cbm_mem_strdup(
    class: i32,
    s: *const c_char,
) -> *mut c_char {
    // SAFETY: Same borrowed string as the underlying allocation.
    unsafe {
        if class == STRING
            && !s.is_null()
            && allocation_failure::fail(
                class,
                Some(CStr::from_ptr(s).to_bytes_with_nul().len()),
            )
        {
            return ptr::null_mut();
        }
        crate::abi_rows::cbm_mem_strdup(class, s)
    }
}
