//! Sorts the changed and deleted files of an update by what other files can see
//! of them. Files that use a changed one are read again, unless only its bodies
//! changed. Some changes leave no certain list of files: then the update
//! declines, and the index is built in full.

use crate::changed_names::ffi::{
    PutName, cbm_rust_surface_adds_names, cbm_rust_surface_removed_names,
};
use crate::closure_kotlin_types::mori_closure_kotlin_type_scope_changed;
use crate::csharp_doc_links::mori_cs_project_may_link;
use crate::delta_rows_ffi::bytes;
use crate::lang_specs::lang;
use crate::native_hash_table::{HashTable, cbm_ht_get};
use crate::rust_module_tree::ModuleTree;
use crate::store_file_records_ffi::SurfaceRow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

/// `closure_partition_t`.
#[repr(C)]
struct Partition {
    /// The changed files, then the deleted ones.
    paths: *const *const c_char,
    changed: c_int,
    deleted: c_int,
    stored: *const SurfaceRow,
    stored_count: c_int,
    fresh: *const SurfaceRow,
    fresh_count: c_int,
    /// The files of the previous index, or null.
    stored_paths: *const HashTable,
    /// Gets the names that are gone.
    removed: *mut c_void,
    put: PutName,
    /// Files whose users are read again. Room for all files.
    dep_targets: *mut *const c_char,
    /// Files with new bodies only. Room for the changed files.
    body_targets: *mut *const c_char,
    dep_count: c_int,
    body_count: c_int,
    surface_changed: c_int,
    deleted_scope_changed: bool,
}

unsafe extern "C" {
    fn cbm_language_for_filename(path: *const c_char) -> c_int;
    fn cbm_closure_language_writes_names(language: c_int) -> bool;
    fn cbm_closure_file_is_traceable(path: *const c_char) -> bool;
    fn cbm_closure_namespace_decline(
        stored: *const c_char,
        fresh: *const c_char,
    ) -> *const c_char;
    fn cbm_closure_scope_is_local(
        stored: *const c_char,
        fresh: *const c_char,
        put: PutName,
        removed: *mut c_void,
    ) -> bool;
    fn cbm_lsp_surface_add_rust_modules(
        modules: *mut c_void,
        row: *const SurfaceRow,
    );
}

type Decline = &'static CStr;

/// # Safety
/// The caller lends the rows and paths, with room in the lists.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_partition_surfaces(
    run: &mut Partition,
) -> *const c_char {
    // SAFETY: the caller upholds it.
    unsafe {
        match run.sort() {
            Err(decline) => decline.as_ptr(),
            Ok(()) if run.rust_modules_moved() => {
                c"rust_module_path_changed".as_ptr()
            }
            Ok(()) => null(),
        }
    }
}

impl Partition {
    /// # Safety
    /// As for [`cbm_rust_partition_surfaces`], for all functions here.
    unsafe fn sort(&mut self) -> Result<(), Decline> {
        // SAFETY: the caller upholds it.
        unsafe {
            let paths = list(self.paths, self.changed + self.deleted);
            let (changed, deleted) = paths.split_at(self.changed as usize);
            // The last stored row of a path counts, and the first new one.
            let stored: HashMap<_, _> = list(self.stored, self.stored_count)
                .iter()
                .map(|row| (bytes(row.path()), row))
                .collect();
            let fresh: HashMap<_, _> = list(self.fresh, self.fresh_count)
                .iter()
                .rev()
                .map(|row| (bytes(row.path()), row))
                .collect();
            for &path in changed {
                let before = stored.get(bytes(path)).copied();
                let Some(after) = fresh.get(bytes(path)) else {
                    return Err(c"missing_surface_row");
                };
                if self.is_new(path) {
                    self.add_changed(path);
                    continue;
                }
                let before = before.ok_or(c"missing_surface_row")?;
                let (old, new) = (before.json(), after.json());
                check_namespace(old, new)?;
                // A changed link leaves an equal row, and declines below.
                if bytes(before.digest()) == bytes(after.digest())
                    && !mori_cs_project_may_link(old)
                {
                    *self.body_targets.add(self.body_count as usize) = path;
                    self.body_count += 1;
                    continue;
                }
                if adds_names(path, old, new) {
                    return Err(c"added_definition_names");
                }
                if !self.is_local(old, new) {
                    return Err(c"doc_scope_changed");
                }
                self.add_changed(path);
            }
            for &path in deleted {
                let before = stored.get(bytes(path)).copied();
                // The text of other files is searched for the names of a
                // deleted file, so its namespace does not matter.
                if self.stored_paths.is_null() || before.is_none() {
                    let old = before.map_or(null(), SurfaceRow::json);
                    check_namespace(old, null())?;
                }
                self.add_dependency(path);
                if let Some(before) = before
                    && !self.is_local(before.json(), null())
                    && (self.stored_paths.is_null()
                        || !cbm_closure_file_is_traceable(path))
                {
                    self.deleted_scope_changed = true;
                }
            }
            Ok(())
        }
    }

    /// The previous index did not have the file.
    unsafe fn is_new(&self, path: *const c_char) -> bool {
        // SAFETY: the set is null or alive, and the path is terminated.
        !self.stored_paths.is_null()
            && unsafe { cbm_ht_get(self.stored_paths, path) }.is_null()
    }

    unsafe fn add_dependency(&mut self, path: *const c_char) {
        // SAFETY: the list has room for all files.
        unsafe { *self.dep_targets.add(self.dep_count as usize) = path };
        self.dep_count += 1;
    }

    unsafe fn add_changed(&mut self, path: *const c_char) {
        self.surface_changed += 1;
        // SAFETY: as above.
        unsafe { self.add_dependency(path) };
    }

    /// Whether the change reaches only files that use this one or a name that
    /// it loses. Records these names.
    unsafe fn is_local(&self, old: *const c_char, new: *const c_char) -> bool {
        // SAFETY: the texts are null or terminated, and `put` takes the set.
        unsafe {
            cbm_closure_scope_is_local(old, new, self.put, self.removed)
                && !mori_cs_project_may_link(old)
                && !mori_cs_project_may_link(new)
                && cbm_rust_surface_removed_names(
                    old,
                    new,
                    self.put,
                    self.removed,
                )
        }
    }

    /// Whether a Rust file that came or went puts other files into other
    /// modules: a crate root, or a file with `#[path]`. Their imports can then
    /// lead elsewhere, and so can those of the files that import them. A changed
    /// `mod`, `use` or alias in a file that stays is a changed scope, which
    /// declines before this.
    unsafe fn rust_modules_moved(&self) -> bool {
        // SAFETY: the caller upholds it.
        unsafe {
            let paths = list(self.paths, self.changed + self.deleted);
            let came_or_went = paths.iter().enumerate().any(|(i, &path)| {
                cbm_language_for_filename(path) == lang::RUST
                    && (i >= self.changed as usize || self.is_new(path))
            });
            if self.stored_paths.is_null() || !came_or_went {
                return false;
            }
            let touched: HashSet<_> =
                paths.iter().map(|&path| bytes(path)).collect();
            let (mut before, mut after) =
                (ModuleTree::default(), ModuleTree::default());
            let add = |tree: &mut ModuleTree, row| {
                let tree = std::ptr::from_mut(tree);
                cbm_lsp_surface_add_rust_modules(tree.cast(), row);
            };
            for row in list(self.stored, self.stored_count) {
                add(&mut before, row);
                if !touched.contains(bytes(row.path())) {
                    add(&mut after, row);
                }
            }
            for row in list(self.fresh, self.fresh_count) {
                add(&mut after, row);
            }
            before.link();
            after.link();
            after.moved(&before)
        }
    }
}

unsafe fn check_namespace(
    old: *const c_char,
    new: *const c_char,
) -> Result<(), Decline> {
    // SAFETY: the texts are null or terminated, and the answer is a literal.
    unsafe {
        let decline = cbm_closure_namespace_decline(old, new);
        if decline.is_null() {
            Ok(())
        } else {
            Err(CStr::from_ptr(decline))
        }
    }
}

/// New names can take over the calls of other files. In the languages that
/// write their names, these files are found by the name.
unsafe fn adds_names(
    path: *const c_char,
    old: *const c_char,
    new: *const c_char,
) -> bool {
    // SAFETY: all texts are terminated.
    unsafe {
        let adds = cbm_rust_surface_adds_names(old, new);
        let language = cbm_language_for_filename(path);
        adds < 0
            || (adds != 0 && !cbm_closure_language_writes_names(language))
            || (language == lang::KOTLIN
                && mori_closure_kotlin_type_scope_changed(old, new))
    }
}

/// # Safety
/// `items` has `count` items that outlive the use, or `count` is 0.
unsafe fn list<'a, T>(items: *const T, count: c_int) -> &'a [T] {
    if count <= 0 {
        return &[];
    }
    // SAFETY: the caller upholds it.
    unsafe { slice::from_raw_parts(items, count as usize) }
}
