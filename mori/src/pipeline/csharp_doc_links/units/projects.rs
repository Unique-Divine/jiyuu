//! Register the project files and their containing directories for the C# resolver.

use super::super::scope::files::InputFile;
use super::{ProjectDirectory, parent};
use crate::ffi_output;
use crate::native_hash_table::{HashTable, cbm_ht_get, cbm_ht_set};
use std::ffi::{CStr, c_char, c_int, c_void};

const PROJECT_EXTENSION: &[u8] = b".csproj";

unsafe extern "C" {
    fn tolower(byte: c_int) -> c_int;
    fn cbm_msb_is_project_scope(scope: *const c_char) -> bool;
    fn cbm_msb_add(
        model: *mut c_void,
        path: *const c_char,
        scope: *const c_char,
    ) -> bool;
    fn cbm_msb_compiles(model: *const c_void, path: *const c_char) -> bool;
}

#[repr(C)]
struct Projects {
    index: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    duplicate:
        unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> *const c_char,
    files: *const InputFile,
    file_count: c_int,
    paths: *mut *mut *const c_char,
    count: *mut c_int,
    directories: *mut HashTable,
    ancestors: *mut HashTable,
    model: *mut c_void,
}

fn project_file(path: &[u8]) -> bool {
    path.len()
        .checked_sub(PROJECT_EXTENSION.len())
        .is_some_and(|start| {
            path[start..].iter().zip(PROJECT_EXTENSION).all(
                |(&byte, &suffix)| {
                    (unsafe { tolower(c_int::from(byte)) })
                        == c_int::from(suffix)
                },
            )
        })
}

impl Projects {
    fn file(&self, id: usize) -> &InputFile {
        // SAFETY: The caller borrows the initialized input file array.
        unsafe { &*self.files.add(id) }
    }

    fn duplicate(&self, name: *const c_char, bytes: usize) -> *const c_char {
        unsafe { (self.duplicate)(self.index, name, bytes) }
    }

    fn directory_ancestors(&self, dir: &CStr) -> bool {
        let bytes = dir.to_bytes();
        let mut len = bytes.len();
        loop {
            let prefix = self.duplicate(dir.as_ptr(), len);
            if prefix.is_null() {
                return false;
            }
            unsafe {
                if !cbm_ht_get(self.ancestors, prefix).is_null() {
                    return true;
                }
                cbm_ht_set(self.ancestors, prefix, prefix.cast_mut().cast());
            }
            if len == 0 {
                return true;
            }
            len = parent(&bytes[..len]);
        }
    }

    fn remember(&self, file: &InputFile, path: &CStr) -> bool {
        let bytes = path.to_bytes();
        let dir_len = parent(bytes);
        let dir = self.duplicate(file.path, dir_len);
        let path = self.duplicate(file.path, bytes.len());
        if dir.is_null() || path.is_null() {
            return false;
        }
        unsafe {
            ffi_output::write((*self.paths).add(*self.count as usize), path);
            *self.count += 1;
        }

        let existing = unsafe { cbm_ht_get(self.directories, dir) }
            .cast::<ProjectDirectory>();
        if !existing.is_null() {
            unsafe { (*existing).count += 1 };
            return true;
        }
        let row = unsafe {
            (self.allocate)(self.index, size_of::<ProjectDirectory>())
        }
        .cast::<ProjectDirectory>();
        let start = bytes
            .iter()
            .rposition(|&byte| byte == b'/')
            .map_or(0, |slash| slash + 1);
        let stem = self.duplicate(
            unsafe { file.path.add(start) },
            bytes.len() - start - PROJECT_EXTENSION.len(),
        );
        if row.is_null() || stem.is_null() {
            return false;
        }
        unsafe {
            row.write(ProjectDirectory { count: 1, stem });
            ffi_output::written(row, 1);
            cbm_ht_set(self.directories, dir, row.cast());
            self.directory_ancestors(CStr::from_ptr(dir))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_doclink_collect_projects(
    input: *const Projects,
) -> bool {
    // SAFETY: The builder supplies its exclusive writable index and a live MSBuild model.
    let input = unsafe { &*input };
    let ids = 0..input.file_count as usize;
    let count = ids
        .clone()
        .filter(|&id| {
            let path = unsafe { CStr::from_ptr(input.file(id).path) };
            project_file(path.to_bytes())
        })
        .count();
    let paths = unsafe {
        (input.allocate)(input.index, count * size_of::<*const c_char>())
    }
    .cast();
    unsafe { *input.paths = paths };
    if paths.is_null() {
        return false;
    }
    for id in ids {
        let file = input.file(id);
        let path = unsafe { CStr::from_ptr(file.path) };
        if unsafe {
            cbm_msb_is_project_scope(file.scope)
                && !cbm_msb_add(input.model, file.path, file.scope)
        } {
            return false;
        }
        if project_file(path.to_bytes())
            && unsafe { cbm_msb_compiles(input.model, file.path) }
            && !input.remember(file, path)
        {
            return false;
        }
    }
    true
}
