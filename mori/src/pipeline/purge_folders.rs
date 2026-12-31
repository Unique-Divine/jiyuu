//! Which folders are gone once files are deleted. A repair removes their rows
//! together with the rows of the files.

use std::collections::HashSet;

/// Every folder around `path`, from the outside in.
pub(crate) fn folders(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.iter()
        .enumerate()
        .filter(|&(_, &byte)| byte == b'/')
        .map(|(at, _)| &path[..at])
}

/// The folders around `deleted` that hold none of `files`, each once, in the
/// order in which they appear.
fn emptied<'a>(
    deleted: &[&'a [u8]],
    files: impl Iterator<Item = &'a [u8]>,
) -> Vec<&'a [u8]> {
    let mut seen = HashSet::new();
    let mut gone: Vec<_> = deleted
        .iter()
        .flat_map(|path| folders(path))
        .filter(|folder| seen.insert(*folder))
        .collect();
    if !gone.is_empty() {
        for folder in files.flat_map(folders) {
            seen.remove(folder);
        }
        gone.retain(|folder| seen.contains(folder));
    }
    gone
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use std::ffi::{CStr, c_char, c_int, c_void};

    #[repr(C)]
    struct Operations {
        file: unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char,
        /// The folder is the first `len` bytes of the text.
        folder: unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> bool,
    }

    /// Give every folder that is gone to `folder`. False if that fails.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_emptied_folders(
        data: *mut c_void,
        ops: *const Operations,
        deleted: *const *const c_char,
        deleted_count: c_int,
        file_count: c_int,
    ) -> bool {
        // SAFETY: C lends the table, its state and terminated paths for this
        // call.
        unsafe {
            let ops = &*ops;
            let path = |text| CStr::from_ptr(text).to_bytes();
            let deleted: Vec<_> = (0..deleted_count.max(0) as usize)
                .map(|at| path(*deleted.add(at)))
                .collect();
            let files = (0..file_count).map(|at| path((ops.file)(data, at)));
            super::emptied(&deleted, files).iter().all(|folder| {
                (ops.folder)(data, folder.as_ptr().cast(), folder.len())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gone(deleted: &[&'static str], files: &[&'static str]) -> Vec<String> {
        let deleted: Vec<_> = deleted.iter().map(|p| p.as_bytes()).collect();
        emptied(&deleted, files.iter().map(|path| path.as_bytes()))
            .into_iter()
            .map(|folder| String::from_utf8(folder.to_vec()).unwrap())
            .collect()
    }

    #[test]
    fn a_folder_is_gone_once_no_file_is_below_it() {
        assert_eq!(gone(&["a/b/c.py"], &["a/x.py"]), ["a/b"]);
        assert_eq!(gone(&["a/b/c.py"], &["a/b/d/e.py"]), [""; 0]);
        assert_eq!(gone(&["top.py"], &[]), [""; 0]);
        assert_eq!(
            gone(&["a/b/c.py", "z/y.py", "a/b/d.py"], &["main.py"]),
            ["a", "a/b", "z"]
        );
    }

    #[test]
    fn a_name_that_only_starts_alike_keeps_no_folder() {
        assert_eq!(gone(&["a/b.py"], &["ab/c.py", "a", "a.py"]), ["a"]);
        assert_eq!(gone(&["café/b.py"], &["caf/c.py"]), ["café"]);
    }
}
