//! Stored files that discovery did not list this time. Mori purges a file that is
//! gone, and keeps one that is only left out, such as by the fast mode.

use std::collections::HashSet;

/// What the check on disk says about a file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum OnDisk {
    Gone,
    /// It exists, or nobody can tell.
    Kept,
}

/// The positions of the files to purge and to keep, in stored order.
fn find_absent<'a>(
    listed: impl Iterator<Item = &'a [u8]>,
    stored: impl Iterator<Item = &'a [u8]>,
    mut check: impl FnMut(usize) -> OnDisk,
) -> [Vec<usize>; 2] {
    let listed: HashSet<&[u8]> = listed.collect();
    let mut found = [Vec::new(), Vec::new()];
    for (i, path) in stored.enumerate() {
        // Such a row is an input of the index, not a file.
        if path.starts_with(b".codebase-memory/.semantic-input/")
            || listed.contains(path)
        {
            continue;
        }
        found[usize::from(check(i) == OnDisk::Kept)].push(i);
    }
    found
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{OnDisk, find_absent};
    use crate::delta_rows_ffi::bytes;
    use crate::store_file_records_ffi::HashRow;
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr::null_mut;

    #[repr(C)]
    struct FileInfo {
        _opaque: [u8; 0],
    }

    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        fn cbm_pkgmap_file_at(
            files: *const FileInfo,
            index: c_int,
            path: *mut *const c_char,
        ) -> *const c_char;
    }

    /// `cbm_absent_files_t` in `pipeline_internal.h`. C frees both lists.
    #[repr(C)]
    struct Absent {
        deleted: *mut *mut c_char,
        deleted_count: c_int,
        kept: *mut HashRow,
        kept_count: c_int,
    }

    /// A copy that C frees, or null for null. False without memory.
    ///
    /// # Safety
    /// `text` is null or a terminated text.
    unsafe fn copy(text: *const c_char, out: &mut *const c_char) -> bool {
        if text.is_null() {
            return true;
        }
        // SAFETY: the caller upholds it.
        *out = unsafe { libc::strdup(text) };
        !out.is_null()
    }

    /// `gone` says whether a path no longer exists. False without memory, then
    /// `out` holds what C has to free.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_find_absent_files(
        files: *const FileInfo,
        file_count: c_int,
        stored: *const HashRow,
        stored_count: c_int,
        gone: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
        context: *mut c_void,
        out: &mut Absent,
    ) -> bool {
        // SAFETY: C lends both arrays and their texts for this call, and frees
        // the lists. Each list has room for its rows.
        unsafe {
            let row = |i: usize| &*stored.add(i);
            let [deleted, kept] = find_absent(
                (0..file_count).map(|i| {
                    bytes(cbm_pkgmap_file_at(files, i, &mut std::ptr::null()))
                }),
                (0..stored_count as usize).map(|i| bytes(row(i).text[1])),
                |i| {
                    if gone(context, row(i).text[1]) {
                        OnDisk::Gone
                    } else {
                        OnDisk::Kept
                    }
                },
            );
            *out = Absent {
                deleted: libc::calloc(
                    deleted.len().max(1),
                    size_of::<*mut c_char>(),
                )
                .cast(),
                deleted_count: 0,
                kept: libc::calloc(kept.len().max(1), size_of::<HashRow>())
                    .cast(),
                kept_count: 0,
            };
            if out.deleted.is_null() || out.kept.is_null() {
                libc::free(out.deleted.cast());
                libc::free(out.kept.cast());
                out.deleted = null_mut();
                out.kept = null_mut();
                return false;
            }
            for i in deleted {
                let mut path = std::ptr::null();
                if !copy(row(i).text[1], &mut path) {
                    return false;
                }
                *out.deleted.add(out.deleted_count as usize) = path.cast_mut();
                out.deleted_count += 1;
            }
            for i in kept {
                let from = row(i);
                let to = &mut *out.kept.add(out.kept_count as usize);
                out.kept_count += 1;
                to.mtime_ns = from.mtime_ns;
                to.size = from.size;
                if !copy(from.text[1], &mut to.text[1])
                    || !copy(from.text[2], &mut to.text[2])
                {
                    return false;
                }
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_that_is_gone_is_purged() {
        let stored: [&[u8]; 5] = [
            b".codebase-memory/.semantic-input/git-context-v1",
            b"listed.c",
            b"gone.c",
            b"left-out.c",
            b"gone-too.c",
        ];
        let mut checked = Vec::new();
        let found = find_absent(
            [b"listed.c" as &[u8]].into_iter(),
            stored.into_iter(),
            |i| {
                checked.push(i);
                if stored[i].starts_with(b"gone") {
                    OnDisk::Gone
                } else {
                    OnDisk::Kept
                }
            },
        );
        assert_eq!(found, [vec![2, 4], vec![3]]);
        assert_eq!(checked, [2, 3, 4]);
    }
}
