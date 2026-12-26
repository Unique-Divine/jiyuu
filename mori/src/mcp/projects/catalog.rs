//! A query connection belongs to one catalog visit. Its contents never escape
//! except as owned names or counts.
use super::paths::{Directory, bounded, cache};
use crate::compact::owned;
use crate::ffi_output::{c_str, written};
use crate::request::optional;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{self, null_mut};
use std::sync::OnceLock;
type Handle = *mut c_void;
type Text = *const c_char;
type ProjectIdentityEmit = unsafe extern "C" fn(
    context: *mut c_void,
    name: *const c_char,
    root_path: *const c_char,
) -> c_int;
type ProjectIdentityReader = unsafe extern "C" fn(
    store: *mut c_void,
    name_capacity: usize,
    emit: ProjectIdentityEmit,
    context: *mut c_void,
) -> c_int;
type ProjectStatsReader = unsafe extern "C" fn(
    store: *mut c_void,
    project: *const c_char,
    nodes: *mut c_int,
    edges: *mut c_int,
);
type ProjectMetadataEmit = unsafe extern "C" fn(
    context: *mut c_void,
    root_path: *const c_char,
    indexed_at: *const c_char,
);
type ProjectMetadataReader = unsafe extern "C" fn(
    store: *mut c_void,
    project: *const c_char,
    emit: ProjectMetadataEmit,
    context: *mut c_void,
) -> bool;

struct Readers {
    identity: ProjectIdentityReader,
    stats: ProjectStatsReader,
    metadata: ProjectMetadataReader,
}
static READERS: OnceLock<Readers> = OnceLock::new();

#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_set_project_readers(
    identity: ProjectIdentityReader,
    stats: ProjectStatsReader,
    metadata: ProjectMetadataReader,
) {
    let _ = READERS.set(Readers {
        identity,
        stats,
        metadata,
    });
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Project {
    name: Text,
    indexed_at: Text,
    pub(crate) root_path: Text,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_open_path_query(path: Text) -> Handle;
    fn cbm_store_close(store: Handle);
    fn cbm_store_get_project(
        store: Handle,
        name: Text,
        out: *mut Project,
    ) -> i32;
    fn cbm_project_free_fields(project: *mut Project);
    fn cbm_store_count_nodes(store: Handle, name: Text) -> i32;
    fn cbm_store_count_edges(store: Handle, name: Text) -> i32;
    fn cbm_store_list_projects(
        store: Handle,
        out: *mut *mut Project,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_free_projects(out: *mut Project, count: i32);
    fn cbm_git_branch_resolve(
        path: Text,
        is_git: *mut bool,
        out: *mut c_char,
        n: usize,
    ) -> i32;
    fn cbm_file_size(path: Text) -> i64;
    fn cbm_mcp_project_scan_should_stop(server: Handle, name: Text) -> bool;
    fn cbm_mcp_read_request_cancelled(server: Handle) -> bool;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_read_project_stats(
    store: Handle,
    name: Text,
    nodes: *mut i32,
    edges: *mut i32,
) {
    // SAFETY: The caller provides a live store and two disjoint count outputs.
    unsafe {
        if let Some(readers) = READERS.get() {
            (readers.stats)(store, name, nodes, edges);
        } else {
            *nodes = cbm_store_count_nodes(store, name);
            *edges = cbm_store_count_edges(store, name);
        }
        written(nodes, 1);
        written(edges, 1);
    }
}

unsafe extern "C" fn metadata(context: Handle, root: Text, indexed: Text) {
    // SAFETY: The reader lends both strings and returns the project pointer unchanged.
    unsafe {
        let out = &mut *context.cast::<Project>();
        out.root_path =
            optional(root).map_or(null_mut(), |s| owned(s.to_bytes()));
        out.indexed_at =
            optional(indexed).map_or(null_mut(), |s| owned(s.to_bytes()));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_read_project_metadata(
    store: Handle,
    name: Text,
    out: *mut Project,
) -> bool {
    // SAFETY: The caller lends an open store, a name and initialized project fields.
    unsafe {
        if let Some(readers) = READERS.get() {
            let ok = (readers.metadata)(store, name, metadata, out.cast());
            if ok {
                written(out, 1);
            }
            ok
        } else {
            cbm_store_get_project(store, name, out) == 0
        }
    }
}

pub(crate) struct Store(pub(crate) Handle);
impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: This handle owns one query connection.
        unsafe {
            cbm_store_close(self.0);
        }
    }
}
impl Store {
    pub(crate) fn open(path: &CStr) -> Option<Self> {
        // SAFETY: The store copies the terminated path.
        let raw = unsafe { cbm_store_open_path_query(c_str(path)) };
        if raw.is_null() { None } else { Some(Self(raw)) }
    }

    pub(crate) fn primary(&self, cap: usize) -> Option<CString> {
        let mut rows = null_mut();
        let mut count = 0;
        // SAFETY: List and strings are borrowed only until the paired release.
        unsafe {
            let ok = cbm_store_list_projects(self.0, &mut rows, &mut count) == 0;
            let mut primary = None;
            if ok && !rows.is_null() {
                for row in
                    std::slice::from_raw_parts(rows, count.max(0) as usize)
                {
                    let Some(name) = optional(row.name) else {
                        continue;
                    };
                    if name.is_empty()
                        || name.to_bytes().windows(2).any(|s| s == b"::")
                    {
                        continue;
                    }
                    if primary.is_some() {
                        primary = None;
                        break;
                    }
                    primary = Some(bounded(&[name.to_bytes()], cap));
                }
            }
            cbm_store_free_projects(rows, count);
            primary
        }
    }
}

#[derive(Default)]
pub(crate) struct NativeRecord {
    pub(crate) name: CString,
    pub(crate) root: CString,
    pub(crate) file: CString,
    pub(crate) branch: Option<CString>,
    pub(crate) nodes: i32,
    pub(crate) edges: i32,
    pub(crate) size_bytes: i64,
    populated: bool,
}
impl NativeRecord {
    pub(crate) fn identity(&self) -> (&CStr, &CStr, &CStr) {
        (&self.name, &self.root, &self.file)
    }
    pub(crate) fn branch(&self) -> Option<&CStr> {
        self.branch.as_deref()
    }
}

unsafe extern "C" fn emit(context: Handle, name: Text, root: Text) -> i32 {
    // SAFETY: The callback borrows the output record and two terminated strings.
    unsafe {
        let (Some(name), Some(root)) = (optional(name), optional(root)) else {
            return -1;
        };
        let record = &mut *context.cast::<NativeRecord>();
        record.name = name.to_owned();
        record.root = root.to_owned();
    }
    1
}

pub(crate) fn full_path(dir: &CStr, file: &CStr) -> CString {
    bounded(&[dir.to_bytes(), b"/", file.to_bytes()], 2048)
}

pub(crate) fn identity(
    dir: &CStr,
    file: &CStr,
    size_bytes: i64,
) -> Result<Option<NativeRecord>, ()> {
    let Some(store) = Store::open(&full_path(dir, file)) else {
        return Ok(None);
    };
    let mut record = NativeRecord {
        file: file.to_owned(),
        size_bytes,
        ..NativeRecord::default()
    };
    // SAFETY: The reader copies the identity synchronously. In the native runner
    // the store returns owned project fields, released after copying the root.
    unsafe {
        if let Some(readers) = READERS.get() {
            match (readers.identity)(
                store.0,
                1024,
                emit,
                ptr::from_mut(&mut record).cast(),
            ) {
                1 => {}
                -1 => return Err(()),
                _ => return Ok(None),
            }
        } else {
            let Some(name) = store.primary(1024) else {
                return Ok(None);
            };
            let mut row = Project::default();
            if cbm_store_get_project(store.0, c_str(&name), &mut row) == 0 {
                let root = optional(row.root_path).map(CStr::to_owned);
                cbm_project_free_fields(&mut row);
                record.root = root.ok_or(())?;
            }
            record.name = name;
        }
    }
    Ok(Some(record))
}

pub(crate) struct Catalog {
    server: Handle,
    path: CString,
    entries: Option<Directory>,
}
impl Catalog {
    pub(crate) unsafe fn open(server: Handle) -> Result<Self, *mut c_char> {
        let path = cache(1024);
        let Some(entries) = Directory::open(&path) else {
            let msg=bounded(&[br#"{"error":"cannot read cache directory: "#,path.as_bytes(),br#"","hint":"Check directory permissions or run index_repository first."}"#],1024);
            return Err(crate::protocol::error_text(&msg));
        };
        Ok(Self {
            server,
            path,
            entries: Some(entries),
        })
    }

    pub(crate) fn next(
        &mut self,
    ) -> Result<Option<NativeRecord>, crate::project_listing::ListError> {
        use crate::project_listing::ListError;
        let Some(entries) = &mut self.entries else {
            return Ok(None);
        };
        for name in entries {
            // SAFETY: The session lives until the catalog is dropped.
            if unsafe {
                cbm_mcp_project_scan_should_stop(self.server, c_str(&name))
            } {
                return Err(ListError::Cancelled);
            }
            let file = full_path(&self.path, &name);
            // SAFETY: The filesystem only borrows the terminated path.
            let size = unsafe { cbm_file_size(c_str(&file)) };
            if size >= 0
                && let Some(row) = identity(&self.path, &name, size)
                    .map_err(|_| ListError::Collect)?
            {
                return Ok(Some(row));
            }
        }
        self.entries = None;
        Ok(None)
    }

    pub(crate) fn hydrate_row(
        &self,
        record: &mut NativeRecord,
        stats: bool,
    ) -> Result<(), crate::project_listing::ListError> {
        use crate::project_listing::ListError;
        // SAFETY: The borrowed server and terminated row fields are live through this visit.
        unsafe {
            if cbm_mcp_read_request_cancelled(self.server) {
                return Err(ListError::Cancelled);
            }
            if record.populated {
                return Ok(());
            }
            if stats {
                let db = Store::open(&full_path(&self.path, &record.file))
                    .ok_or(ListError::Populate)?;
                cbm_mcp_read_project_stats(
                    db.0,
                    c_str(&record.name),
                    &mut record.nodes,
                    &mut record.edges,
                );
            }
            if !record.root.is_empty() {
                let mut git = false;
                let mut buf = [0; 4096];
                cbm_git_branch_resolve(
                    c_str(&record.root),
                    &mut git,
                    buf.as_mut_ptr(),
                    buf.len(),
                );
                if git && buf[0] != 0 {
                    record.branch =
                        Some(CStr::from_ptr(buf.as_ptr()).to_owned());
                }
            }
        }
        record.populated = true;
        Ok(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_project_root_from_store(
    store: Handle,
    name: Text,
) -> *mut c_char {
    if store.is_null() || name.is_null() {
        return null_mut();
    }
    let mut row = Project::default();
    // SAFETY: The caller lends the open store and name. Copy before releasing the row.
    unsafe {
        if cbm_store_get_project(store, name, &mut row) != 0 {
            return null_mut();
        }
        let root =
            optional(row.root_path).map_or(null_mut(), |s| owned(s.to_bytes()));
        cbm_project_free_fields(&mut row);
        root
    }
}
