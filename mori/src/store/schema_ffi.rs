use super::store_param::Param;
use super::store_schema::{self as schema, Counts, Scope};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

type Store = *mut c_void;
type Text = *const c_char;
#[repr(C)]
#[derive(Default)]
pub(crate) struct List<T> {
    pub(crate) items: *mut T,
    pub(crate) len: i32,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct Entry {
    pub(crate) name: Text,
    pub(crate) count: i32,
    pub(crate) props: List<Text>,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct Schema {
    pub(crate) labels: List<Entry>,
    pub(crate) types: List<Entry>,
    pub(crate) patterns: List<Text>,
    pub(crate) functions: List<Text>,
    pub(crate) classes: List<Text>,
    pub(crate) names: List<Text>,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(store: Store) -> *mut sqlite3;
    fn cbm_store_count_nodes(store: Store, project: Text) -> i32;
    fn cbm_store_count_edges(store: Store, project: Text) -> i32;
    fn store_set_error_sqlite(store: Store, prefix: Text);
}

unsafe fn bytes<'a>(s: Text) -> &'a [u8] {
    if s.is_null() {
        return &[];
    }
    // SAFETY: Input strings remain live and terminated throughout the call.
    unsafe { CStr::from_ptr(s) }.to_bytes()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_normalize_arch_path(
    path: Text,
    out: *mut c_char,
    size: usize,
) -> bool {
    if out.is_null() || size == 0 {
        return false;
    }
    // SAFETY: Caller lends a terminated path and a buffer of size bytes.
    unsafe {
        let value = schema::normalize(bytes(path), size - 1);
        if value.is_empty() {
            return false;
        }
        ptr::copy_nonoverlapping(value.as_ptr(), out.cast(), value.len());
        *out.add(value.len()) = 0;
    }
    true
}

unsafe fn count(store: Store, project: Text, path: Text, edges: bool) -> i32 {
    // SAFETY: The store owns its database through this synchronous read.
    unsafe {
        let raw = cbm_store_get_db(store);
        if raw.is_null() || project.is_null() {
            return 0;
        }
        let Some(scope) = Scope::new(bytes(path)) else {
            return if edges {
                cbm_store_count_edges(store, project)
            } else {
                cbm_store_count_nodes(store, project)
            };
        };
        let Ok(db) = Connection::from_handle(raw) else {
            return -1;
        };
        scope.count(&db, Param::Text(bytes(project)), edges)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_count_nodes_scoped(
    store: Store,
    project: Text,
    path: Text,
) -> i32 {
    // SAFETY: Forward borrowed arguments under the store contract.
    unsafe { count(store, project, path, false) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_count_edges_scoped(
    store: Store,
    project: Text,
    path: Text,
) -> i32 {
    // SAFETY: Forward borrowed arguments under the store contract.
    unsafe { count(store, project, path, true) }
}

impl<T> List<T> {
    unsafe fn clear(&mut self, mut release: impl FnMut(&mut T)) {
        if self.items.is_null() {
            return;
        }
        // SAFETY: The native list contains len initialized elements in a C allocation.
        unsafe {
            for entry in slice::from_raw_parts_mut(self.items, self.len as usize)
            {
                release(entry);
            }
            libc::free(self.items.cast());
        }
    }
}

fn export(rows: Vec<Counts>, out: &mut List<Entry>) -> Result<(), ()> {
    // SAFETY: calloc initializes every pointer to null for partial cleanup.
    unsafe {
        out.items = libc::calloc(rows.len().max(8), size_of::<Entry>()).cast();
        if out.items.is_null() {
            return Err(());
        }
        for row in rows {
            let entry = &mut *out.items.add(out.len as usize);
            out.len += 1;
            entry.name = libc::strdup(row.name.as_ptr());
            if entry.name.is_null() {
                return Err(());
            }
            entry.count = row.count;
            if row.properties.is_empty() {
                continue;
            }
            entry.props.items =
                libc::calloc(row.properties.len(), size_of::<Text>()).cast();
            if entry.props.items.is_null() {
                return Err(());
            }
            for value in row.properties {
                let copy = libc::strdup(value.as_ptr());
                if copy.is_null() {
                    return Err(());
                }
                *entry.props.items.add(entry.props.len as usize) = copy;
                entry.props.len += 1;
            }
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_schema_free(out: *mut Schema) {
    // SAFETY: The caller returns one initialized schema including its C allocations.
    unsafe {
        let Some(s) = out.as_mut() else {
            return;
        };
        let release = |p: &mut Text| libc::free((*p).cast_mut().cast());
        for list in [&mut s.labels, &mut s.types] {
            list.clear(|entry| {
                release(&mut entry.name);
                entry.props.clear(release);
            });
        }
        for list in [
            &mut s.patterns,
            &mut s.functions,
            &mut s.classes,
            &mut s.names,
        ] {
            list.clear(release);
        }
        *s = Schema::default();
    }
}

unsafe fn read(
    store: Store,
    project: Text,
    path: Text,
    props: bool,
    out: *mut Schema,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller supplies writable output and lends the store and input strings.
    unsafe {
        out.write(Schema::default());
        let raw = cbm_store_get_db(store);
        if raw.is_null() {
            return -1;
        }
        let Ok(db) = Connection::from_handle(raw) else {
            return -1;
        };
        let project = if project.is_null() {
            Param::Null
        } else {
            Param::Text(bytes(project))
        };
        let scope = Scope::new(bytes(path));
        for edges in [false, true] {
            let mut rows = Vec::new();
            let result = schema::counts(
                &db,
                project,
                scope.as_ref(),
                edges,
                props,
                &mut rows,
            );
            let list = if edges {
                &mut (*out).types
            } else {
                &mut (*out).labels
            };
            if matches!(result, Err(schema::Error::Prepare))
                || export(rows, list).is_err()
            {
                cbm_store_schema_free(out);
                return -1;
            }
            if result.is_err() {
                store_set_error_sqlite(store, c"row scan aborted".as_ptr());
                return -1;
            }
        }
    }
    0
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_schema(
    store: Store,
    project: Text,
    out: *mut Schema,
) -> i32 {
    // SAFETY: Forward the borrowed store, name and output under the schema contract.
    unsafe { read(store, project, ptr::null(), true, out) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_schema_counts_scoped(
    store: Store,
    project: Text,
    path: Text,
    out: *mut Schema,
) -> i32 {
    // SAFETY: Forward the borrowed store, names and output under the schema contract.
    unsafe { read(store, project, path, false, out) }
}
