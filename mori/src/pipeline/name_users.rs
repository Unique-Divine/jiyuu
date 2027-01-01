//! Finds the files that an update has to read again because of a name: the
//! change gives or takes away the name, or a Go method with that name has other
//! values now. Stored links do not show these files.

use crate::closure_kotlin_types::changed as changed_types;
use crate::closure_names::{
    ChangedName, DEFINITION, ScanFile, mori_closure_find_names,
};
use crate::delta_rows_ffi::{Store, bytes, connection};
use crate::go_value_files;
use crate::lang_specs::lang;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use crate::path_alias::ffi::Aliases;
use crate::path_names::Language;
use crate::path_names::ffi::{
    PathChange, PutName, cbm_rust_bound_names, cbm_rust_path_names,
};
use crate::store_file_records_ffi::{HashRow, SurfaceRow};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

/// The first fields of `closure_names_t`.
#[repr(C)]
struct NameList {
    items: *const ChangedName,
    count: usize,
    cap: usize,
    failed: bool,
}

/// `cbm_file_info_t`.
#[repr(C)]
pub(crate) struct FileInfo {
    path: *const c_char,
    pub(crate) rel_path: *const c_char,
    language: c_int,
    size: i64,
    mtime_ns: i64,
}

/// `closure_name_users_t`.
#[repr(C)]
struct NameUsers {
    store: Store,
    project: *const c_char,
    repo: *const c_char,
    aliases: *const Aliases,
    /// The Go methods with other values.
    methods: *const NameList,
    /// The names so far. `put_name` adds more.
    names: *mut NameList,
    put_name: PutName,
    /// The changed files, then the deleted ones.
    paths: *const *const c_char,
    changed: c_int,
    deleted: c_int,
    stored_rows: *const SurfaceRow,
    stored_row_count: c_int,
    fresh_rows: *const SurfaceRow,
    fresh_row_count: c_int,
    /// The files of the previous index, or null.
    stored_paths: *const HashTable,
    stored: *const HashRow,
    stored_count: c_int,
    files: *const FileInfo,
    file_count: c_int,
    /// The files that are read again so far. `put_file` adds more.
    dependents: *const *const c_char,
    dependent_count: c_int,
    workers: c_int,
    put_file: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
    data: *mut c_void,
    /// How many files the Go methods added.
    method_files: c_int,
}

unsafe extern "C" {
    fn cbm_language_for_filename(path: *const c_char) -> c_int;
    fn cbm_closure_path_language(path: *const c_char) -> Language;
}

type Decline = &'static CStr;

/// Returns why no certain list of files exists, or null.
///
/// # Safety
/// The caller lends all lists, and the callbacks take `names` and `data`.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_find_name_users(
    run: &mut NameUsers,
) -> *const c_char {
    // SAFETY: the caller upholds it.
    unsafe { run.find() }.map_or_else(CStr::as_ptr, |()| null())
}

impl NameUsers {
    /// # Safety
    /// As for [`cbm_rust_find_name_users`], for all functions here.
    unsafe fn find(&mut self) -> Result<(), Decline> {
        // SAFETY: the caller upholds it.
        unsafe {
            let paths = list(self.paths, self.changed + self.deleted);
            let mut listed: HashSet<Cow<[u8]>> = paths
                .iter()
                .chain(list(self.dependents, self.dependent_count))
                .map(|&path| Cow::Borrowed(bytes(path)))
                .collect();
            self.add_method_files(&mut listed)?;
            self.add_names(paths)?;
            let names = &*self.names;
            if names.failed {
                return Err(c"alloc");
            }
            if names.count == 0 {
                return Ok(());
            }
            let mut files: Vec<_> = list(self.files, self.file_count)
                .iter()
                .filter(|file| !listed.contains(bytes(file.rel_path)))
                .map(|file| ScanFile {
                    path: file.path,
                    rel_path: file.rel_path,
                    markdown: file.language == lang::MARKDOWN,
                    hit: false,
                })
                .collect();
            let read = mori_closure_find_names(
                names.items,
                names.count,
                files.as_mut_ptr(),
                files.len(),
                self.workers,
            );
            let mut users = files.iter().filter(|file| file.hit);
            if read
                && users.all(|file| (self.put_file)(self.data, file.rel_path))
            {
                Ok(())
            } else {
                Err(c"name_scan_failed")
            }
        }
    }

    /// Add the files that can see the values of a changed Go method.
    unsafe fn add_method_files(
        &mut self,
        listed: &mut HashSet<Cow<[u8]>>,
    ) -> Result<(), Decline> {
        // SAFETY: the caller upholds it.
        unsafe {
            let methods = &*self.methods;
            if methods.failed {
                return Err(c"alloc");
            }
            if methods.count == 0 {
                return Ok(());
            }
            let unreadable = c"go_methods_unreadable";
            let db = connection(self.store).ok_or(unreadable)?;
            for method in slice::from_raw_parts(methods.items, methods.count) {
                let found = go_value_files::files(
                    &db,
                    bytes(self.project),
                    bytes(method.text),
                )
                .map_err(|_| unreadable)?;
                for path in found {
                    if listed.contains(path.as_slice()) {
                        continue;
                    }
                    let file =
                        CString::new(path.as_slice()).map_err(|_| unreadable)?;
                    if !(self.put_file)(self.data, file.as_ptr()) {
                        return Err(c"alloc");
                    }
                    self.method_files += 1;
                    listed.insert(Cow::Owned(path));
                }
            }
            Ok(())
        }
    }

    /// Add the names of new and deleted files, and the Kotlin names with
    /// another type. The names of other changed files are on the list already.
    unsafe fn add_names(&self, paths: &[*const c_char]) -> Result<(), Decline> {
        // SAFETY: the caller upholds it.
        unsafe {
            let names = self.names.cast();
            let stored = surfaces(self.stored_rows, self.stored_row_count);
            let fresh = surfaces(self.fresh_rows, self.fresh_row_count);
            let surface = |rows: &HashMap<_, _>, path| {
                rows.get(bytes(path)).copied().unwrap_or(null())
            };
            let current: Vec<_> = list(self.files, self.file_count)
                .iter()
                .map(|file| file.rel_path)
                .collect();
            let previous: Vec<_> = list(self.stored, self.stored_count)
                .iter()
                .map(|row| row.text[1])
                .collect();
            for (i, &path) in paths.iter().enumerate() {
                let deleted = i >= self.changed as usize;
                let (old, new) = (surface(&stored, path), surface(&fresh, path));
                if !deleted && self.is_known(path) {
                    if cbm_language_for_filename(path) == lang::KOTLIN
                        && !old.is_null()
                        && !new.is_null()
                    {
                        for name in
                            types(old, new).ok_or(c"kotlin_types_unreadable")?
                        {
                            (self.put_name)(
                                names,
                                name.as_ptr().cast(),
                                name.len(),
                                DEFINITION,
                            );
                        }
                    }
                    continue;
                }
                let others = if deleted { &current } else { &previous };
                let change = PathChange {
                    repo: self.repo,
                    path,
                    deleted,
                    language: cbm_closure_path_language(path),
                    others: others.as_ptr(),
                    other_count: others.len() as c_int,
                    aliases: self.aliases,
                };
                let decline = cbm_rust_path_names(&change, self.put_name, names);
                if !decline.is_null() {
                    return Err(CStr::from_ptr(decline));
                }
                let surface = if deleted { old } else { new };
                cbm_rust_bound_names(surface, self.put_name, names);
            }
            Ok(())
        }
    }

    unsafe fn is_known(&self, path: *const c_char) -> bool {
        // SAFETY: the set is null or alive, and the path is terminated.
        !self.stored_paths.is_null()
            && !unsafe { cbm_ht_get(self.stored_paths, path) }.is_null()
    }
}

/// The names whose type changed, or `None` if a surface cannot be read.
///
/// # Safety
/// Both texts are terminated.
unsafe fn types(old: *const c_char, new: *const c_char) -> Option<Vec<String>> {
    // SAFETY: the caller upholds it.
    unsafe {
        let old = str::from_utf8(bytes(old)).ok()?;
        let new = str::from_utf8(bytes(new)).ok()?;
        changed_types(old, new).map(|names| names.into_iter().collect())
    }
}

/// The surface of each path. The first row of a path counts.
///
/// # Safety
/// `rows` has `count` rows that outlive the use.
unsafe fn surfaces<'a>(
    rows: *const SurfaceRow,
    count: c_int,
) -> HashMap<&'a [u8], *const c_char> {
    // SAFETY: the caller upholds it.
    unsafe {
        let rows: &[SurfaceRow] = list(rows, count);
        rows.iter()
            .rev()
            .map(|row| (bytes(row.path()), row.json()))
            .collect()
    }
}

/// # Safety
/// `items` has `count` items that outlive the use, or `count` is 0.
pub(crate) unsafe fn list<'a, T>(items: *const T, count: c_int) -> &'a [T] {
    if count <= 0 {
        return &[];
    }
    // SAFETY: the caller upholds it.
    unsafe { slice::from_raw_parts(items, count as usize) }
}
