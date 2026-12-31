//! Find and create namespace paths in the native C# scope index.

use super::super::{NAME_CAPACITY, dispatch::Context};
use super::{MAX_NEST, NONE};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get, cbm_ht_set};
use std::ffi::{c_char, c_int, c_void};
use std::io::Write as _;
use std::{ptr, slice};

pub(super) const KEY_CAPACITY: usize = NAME_CAPACITY + 16;
const INITIAL_CAPACITY: c_int = 256;

#[repr(C)]
pub(in crate::csharp_doc_links) struct Namespace {
    pub(super) parent: c_int,
    depth: c_int,
    pub(super) name: *const c_char,
    pub(super) declared: bool,
    pub(super) product: bool,
    pub(super) standard: bool,
}

impl Namespace {
    pub(in crate::csharp_doc_links) fn root() -> Self {
        Self {
            parent: -1,
            depth: 0,
            name: ffi_output::c_str(c""),
            declared: false,
            product: false,
            standard: false,
        }
    }
}

#[repr(C)]
pub(super) struct NamespaceTable {
    pub(super) rows: *mut *mut Namespace,
    pub(super) count: *mut c_int,
    capacity: *mut c_int,
    pub(super) keys: *mut HashTable,
    index: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    duplicate:
        unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> *const c_char,
}

pub(super) fn format_key(
    output: &mut [u8],
    parent: c_int,
    name: &[u8],
) -> Option<usize> {
    if name.is_empty() || name.len() >= NAME_CAPACITY {
        return None;
    }
    let capacity = output.len();
    let mut writer = output;
    write!(writer, "{parent}\x1f").ok()?;
    // snprintf with a string precision ends at the first NUL within the span.
    let count = name
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(name.len());
    writer.write_all(&name[..count]).ok()?;
    writer.write_all(b"\0").ok()?;
    Some(capacity - writer.len() - 1)
}

fn get(keys: *const HashTable, key: &[u8]) -> c_int {
    // SAFETY: The caller provides a native table and a NUL-terminated key.
    ffi_output::bytes(key);
    let id = unsafe { cbm_ht_get(keys, key.as_ptr().cast()) } as isize;
    if id > 0 { (id - 1) as c_int } else { NONE }
}

impl NamespaceTable {
    /// An empty table for tests that never look up or create a namespace.
    #[cfg(test)]
    pub(super) fn for_test(
        rows: *mut *mut Namespace,
        count: *mut c_int,
        capacity: *mut c_int,
        allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    ) -> Self {
        unsafe extern "C" fn no_copy(
            _: *mut c_void,
            _: *const c_char,
            _: usize,
        ) -> *const c_char {
            ptr::null()
        }
        Self {
            rows,
            count,
            capacity,
            keys: ptr::null_mut(),
            index: ptr::null_mut(),
            allocate,
            duplicate: no_copy,
        }
    }

    fn depth(&self, id: c_int) -> c_int {
        // SAFETY: The current or newly created namespace belongs to this table.
        unsafe { (*(*self.rows).add(id as usize)).depth }
    }

    fn ensure_capacity(&self, count: c_int) -> Option<()> {
        // SAFETY: The index supplies its live namespace pointers and capacity.
        let capacity = unsafe { *self.capacity };
        if count < capacity {
            return Some(());
        }
        let grown_capacity = if capacity > 0 {
            capacity.checked_mul(2)?
        } else {
            INITIAL_CAPACITY
        };
        let bytes =
            (grown_capacity as usize).checked_mul(size_of::<Namespace>())?;
        let grown =
            unsafe { (self.allocate)(self.index, bytes) }.cast::<Namespace>();
        if grown.is_null() {
            return None;
        }
        // SAFETY: The arena allocation holds the existing rows and the next row.
        unsafe {
            if count > 0 {
                ptr::copy_nonoverlapping(*self.rows, grown, count as usize);
                ffi_output::written(grown, count as usize);
            }
            *self.rows = grown;
            *self.capacity = grown_capacity;
        }
        Some(())
    }

    fn make(&self, parent: c_int, name: &[u8]) -> Option<c_int> {
        let mut key = [0u8; KEY_CAPACITY];
        let key_len = format_key(&mut key, parent, name)?;
        let found = get(self.keys, &key);
        if found >= 0 {
            return Some(found);
        }
        // SAFETY: The index still owns the live count and arena allocator.
        let id = unsafe { *self.count };
        self.ensure_capacity(id)?;
        let stored_key = unsafe {
            (self.duplicate)(self.index, key.as_ptr().cast(), key_len)
        };
        let stored_name = unsafe {
            (self.duplicate)(self.index, name.as_ptr().cast(), name.len())
        };
        if stored_key.is_null() || stored_name.is_null() {
            return None;
        }
        let namespace = Namespace {
            parent,
            depth: self.depth(parent) + 1,
            name: stored_name,
            declared: false,
            product: false,
            standard: false,
        };
        // SAFETY: Capacity is reserved and both strings live with the index arena.
        unsafe {
            let row = (*self.rows).add(id as usize);
            row.write(namespace);
            ffi_output::written(row, 1);
            *self.count = id + 1;
            cbm_ht_set(
                self.keys,
                stored_key,
                ptr::without_provenance_mut((id + 1) as usize),
            );
        }
        Some(id)
    }

    pub(super) fn make_path(
        &self,
        start: c_int,
        mut path: &[u8],
    ) -> Option<c_int> {
        let mut current = start;
        while current >= 0 && !path.is_empty() {
            if self.depth(current) >= MAX_NEST {
                return None;
            }
            let dot = path.iter().position(|&byte| byte == b'.');
            current = self.make(current, &path[..dot.unwrap_or(path.len())])?;
            path = dot.map_or(&[], |dot| &path[dot + 1..]);
        }
        Some(current)
    }
}

pub(in crate::csharp_doc_links) unsafe fn find_namespace(
    keys: *const HashTable,
    parent: c_int,
    name: *const c_char,
    len: usize,
) -> c_int {
    if len == 0 || len >= NAME_CAPACITY {
        return NONE;
    }
    // SAFETY: The lookup's segment and hash table are live for this call.
    let name = unsafe { slice::from_raw_parts(name.cast(), len) };
    let mut key = [0u8; KEY_CAPACITY];
    format_key(&mut key, parent, name).map_or(NONE, |_| get(keys, &key))
}

// A hidden namespace cannot shadow a name at an outer scope level.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_namespace_in_view(
    keys: *const HashTable,
    rows: *const Namespace,
    context: *const Context,
    parent: c_int,
    name: *const c_char,
    len: usize,
) -> c_int {
    // SAFETY: The lookup context and the namespace rows belong to the live index.
    let context = unsafe { &*context };
    let child = unsafe { find_namespace(keys, parent, name, len) };
    if child >= 0
        && context.product
        && !unsafe { (*rows.add(child as usize)).product }
    {
        if !context.passed_over.is_null() {
            unsafe { ffi_output::write(context.passed_over, true) };
        }
        return NONE;
    }
    child
}

// An open namespace may contain names supplied outside the repository.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_namespace_open(
    row: *const Namespace,
) -> bool {
    // SAFETY: The caller supplies an initialized row from the live namespace table.
    let row = unsafe { &*row };
    !row.declared || row.standard
}
