//! Record and undo the namespace and quarantine changes made by one scope.

use super::NONE;
use super::namespaces::{KEY_CAPACITY, NamespaceTable, format_key};
use crate::native_hash_table::{
    HashTable, cbm_ht_delete, cbm_ht_get, cbm_ht_set,
};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
struct NamespaceFlags {
    namespace: c_int,
    declared: bool,
    product: bool,
}

#[repr(C)]
struct Mark {
    table: *mut HashTable,
    key: *const c_char,
}

#[repr(C)]
struct Undo {
    namespaces: c_int,
    flags: *mut NamespaceFlags,
    flag_count: c_int,
    flag_capacity: c_int,
    marks: *mut Mark,
    mark_count: c_int,
    mark_capacity: c_int,
}

type Allocate = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;
type Release = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
pub(super) struct Transaction {
    index: *mut c_void,
    pub(super) table: *const NamespaceTable,
    undo: *mut Undo,
    quarantine: *mut HashTable,
    test_quarantine: *mut HashTable,
    allocate: Allocate,
    release: Release,
    duplicate: unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
}

impl Transaction {
    fn reserve<T>(
        &self,
        rows: &mut *mut T,
        count: c_int,
        capacity: &mut c_int,
    ) -> Option<()> {
        if count < *capacity {
            return Some(());
        }
        let next = if *capacity > 0 {
            capacity.checked_mul(2)?
        } else {
            16
        };
        let bytes = (next as usize).checked_mul(size_of::<T>())?;
        let new = unsafe { (self.allocate)(self.index, bytes) }.cast::<T>();
        if new.is_null() {
            return None;
        }
        // SAFETY: The new table has room for the recorded rows and one more.
        unsafe {
            if count > 0 {
                ptr::copy_nonoverlapping(*rows, new, count as usize);
            }
            (self.release)((*rows).cast());
        }
        *rows = new;
        *capacity = next;
        Some(())
    }

    fn save_flags(
        &self,
        table: &NamespaceTable,
        undo: &mut Undo,
        id: c_int,
    ) -> Option<()> {
        if id >= undo.namespaces {
            return Some(());
        }
        self.reserve(&mut undo.flags, undo.flag_count, &mut undo.flag_capacity)?;
        // SAFETY: The namespace existed before this scope and the undo row fits.
        unsafe {
            let namespace = &*(*table.rows).add(id as usize);
            undo.flags
                .add(undo.flag_count as usize)
                .write(NamespaceFlags {
                    namespace: id,
                    declared: namespace.declared,
                    product: namespace.product,
                });
        }
        undo.flag_count += 1;
        Some(())
    }

    pub(super) fn publish_namespace(
        &self,
        parent: c_int,
        path: &CStr,
        test: bool,
    ) -> Option<c_int> {
        // SAFETY: The native scope parser is the only writer of this index.
        let table = unsafe { &*self.table };
        let id = table.make_path(parent, path.to_bytes())?;
        if id < 0 {
            return None;
        }
        let undo = unsafe { &mut *self.undo };
        self.save_flags(table, undo, id)?;
        let rows = unsafe { *table.rows };
        unsafe { (*rows.add(id as usize)).declared = true };
        if !test {
            let mut current = id;
            while current > 0 {
                let row = unsafe { rows.add(current as usize) };
                if unsafe { (*row).product } {
                    break;
                }
                self.save_flags(table, undo, current)?;
                current = unsafe {
                    (*row).product = true;
                    (*row).parent
                };
            }
        }
        Some(id)
    }

    pub(super) fn quarantine(
        &self,
        name: *const c_char,
        test: bool,
    ) -> Option<()> {
        let table = if test {
            self.test_quarantine
        } else {
            self.quarantine
        };
        if !unsafe { cbm_ht_get(table, name) }.is_null() {
            return Some(());
        }
        let key = unsafe { (self.duplicate)(self.index, name) };
        if key.is_null() {
            return None;
        }
        let undo = unsafe { &mut *self.undo };
        self.reserve(&mut undo.marks, undo.mark_count, &mut undo.mark_capacity)?;
        unsafe {
            cbm_ht_set(table, key, key.cast_mut().cast());
            undo.marks
                .add(undo.mark_count as usize)
                .write(Mark { table, key });
        }
        undo.mark_count += 1;
        Some(())
    }

    pub(super) fn begin(&self) {
        // SAFETY: The builder owns the scope's undo record and namespace count.
        let (undo, table) = unsafe { (&mut *self.undo, &*self.table) };
        undo.namespaces = unsafe { *table.count };
        undo.flag_count = 0;
        undo.mark_count = 0;
    }

    pub(super) fn rollback(&self) {
        // SAFETY: The builder owns the scope's undo record and native name tables.
        let (undo, table) = unsafe { (&mut *self.undo, &*self.table) };
        for i in (0..undo.mark_count as usize).rev() {
            let mark = unsafe { &*undo.marks.add(i) };
            unsafe { cbm_ht_delete(mark.table, mark.key) };
        }
        let namespaces = unsafe { *table.rows };
        for i in (0..undo.flag_count as usize).rev() {
            let flags = unsafe { &*undo.flags.add(i) };
            let namespace =
                unsafe { &mut *namespaces.add(flags.namespace as usize) };
            namespace.declared = flags.declared;
            namespace.product = flags.product;
        }
        let count = unsafe { *table.count };
        for id in (undo.namespaces..count).rev() {
            let namespace = unsafe { &*namespaces.add(id as usize) };
            let name = unsafe { CStr::from_ptr(namespace.name) };
            let mut key = [0; KEY_CAPACITY];
            if format_key(&mut key, namespace.parent, name.to_bytes()).is_some()
            {
                unsafe { cbm_ht_delete(table.keys, key.as_ptr().cast()) };
            }
        }
        unsafe { *table.count = undo.namespaces };
        undo.flag_count = 0;
        undo.mark_count = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scope_namespace(
    transaction: *const Transaction,
    parent: c_int,
    path: *const c_char,
    test: bool,
) -> c_int {
    // SAFETY: The parser owns the live scope transaction and its path string.
    let (transaction, path) = unsafe { (&*transaction, CStr::from_ptr(path)) };
    transaction
        .publish_namespace(parent, path, test)
        .unwrap_or(NONE)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scope_quarantine(
    transaction: *const Transaction,
    name: *const c_char,
    test: bool,
) -> bool {
    // SAFETY: The parser owns the live scope transaction and its name string.
    (unsafe { &*transaction }).quarantine(name, test).is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scope_begin(
    transaction: *const Transaction,
) {
    // SAFETY: The parser owns the live scope transaction and index.
    (unsafe { &*transaction }).begin();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_scope_rollback(
    transaction: *const Transaction,
) {
    // SAFETY: The parser owns the live scope transaction and index.
    (unsafe { &*transaction }).rollback();
}
