//! Which rows of an imported index still describe the files of this checkout.
//!
//! Git names what differs from the commit that the index was built at. A row
//! gets the local stamp of its file, and the next run skips that file, only if
//! the commit has the file and nothing changed it since. All other rows keep
//! the stamps of the other machine, and their files are read again.

use crate::artifact_basis::{Stamp, is_own_row};
use std::collections::HashSet;

/// What Git answered. Each list has a NUL after every path.
struct Lists<'a> {
    changed: &'a [u8],
    untracked: &'a [u8],
    /// The files of the commit. Git reports no change of an ignored file, so a
    /// row is reused only if it is named here.
    tracked: &'a [u8],
}

struct Paths<'a> {
    changed: HashSet<&'a [u8]>,
    tracked: HashSet<&'a [u8]>,
}

/// The paths of a list. A list that was cut off is refused, because the file
/// that is missing from it would look unchanged.
fn paths(list: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let paths = match list {
        [] => list,
        [paths @ .., 0] => paths,
        _ => return None,
    };
    Some(
        paths
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty()),
    )
}

impl<'a> Paths<'a> {
    fn new(lists: &Lists<'a>) -> Option<Self> {
        Some(Self {
            changed: paths(lists.changed)?
                .chain(paths(lists.untracked)?)
                .collect(),
            tracked: paths(lists.tracked)?.collect(),
        })
    }

    /// The rows to stamp again, by their position, and how many of them have
    /// no file here.
    fn reusable<'r>(
        &self,
        rows: impl Iterator<Item = &'r [u8]>,
        mut disk: impl FnMut(&[u8]) -> Option<Stamp>,
    ) -> (Vec<(usize, Stamp)>, usize) {
        let (mut reused, mut skipped) = (Vec::new(), 0);
        for (at, path) in rows.enumerate() {
            if is_own_row(path)
                || !self.tracked.contains(path)
                || self.changed.contains(path)
            {
                continue;
            }
            match disk(path) {
                Some(stamp) => reused.push((at, stamp)),
                None => skipped += 1,
            }
        }
        (reused, skipped)
    }
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Lists, Paths, Stamp};
    use crate::artifact_basis::ffi::bytes;
    use crate::store_file_records_ffi::HashRow;
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::ptr::null;
    use std::slice::from_raw_parts;

    #[repr(C)]
    struct CList {
        text: *const u8,
        len: usize,
    }

    #[repr(C)]
    struct CLists {
        changed: CList,
        untracked: CList,
        tracked: CList,
    }

    #[repr(C)]
    struct Operations {
        rows: unsafe extern "C" fn(
            *mut c_void,
            *mut *const HashRow,
            *mut c_int,
        ) -> c_int,
        disk: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *mut i64,
            *mut i64,
        ) -> c_int,
        save: unsafe extern "C" fn(*mut c_void, *const HashRow, c_int) -> c_int,
    }

    #[repr(C)]
    struct Counts {
        restamped: c_int,
        changed: c_int,
        skipped: c_int,
    }

    unsafe fn list<'a>(list: &CList) -> &'a [u8] {
        if list.len == 0 {
            return &[];
        }
        // SAFETY: C lends `len` bytes.
        unsafe { from_raw_parts(list.text, list.len) }
    }

    /// 0, 1 if a list of Git is cut off, or 2 if the index cannot be read or
    /// written. `*counts` is set if the result is 0.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_reuse(
        data: *mut c_void,
        ops: *const Operations,
        lists: *const CLists,
        project: *const c_char,
        counts: *mut Counts,
    ) -> c_int {
        // SAFETY: C lends the lists, the table and its state for this call.
        // The rows and their texts live until it ends.
        unsafe {
            let (ops, lists) = (&*ops, &*lists);
            let Some(paths) = Paths::new(&Lists {
                changed: list(&lists.changed),
                untracked: list(&lists.untracked),
                tracked: list(&lists.tracked),
            }) else {
                return 1;
            };
            let (mut rows, mut count) = (null(), 0);
            if (ops.rows)(data, &mut rows, &mut count) != 0 {
                return 2;
            }
            let rows = match count {
                1.. => from_raw_parts(rows, count as usize),
                _ => &[],
            };
            let disk = |path: &[u8]| {
                let path = CString::new(path).ok()?;
                let mut stamp = Stamp {
                    mtime_ns: 0,
                    size: 0,
                };
                let found = (ops.disk)(
                    data,
                    path.as_ptr(),
                    &mut stamp.mtime_ns,
                    &mut stamp.size,
                );
                (found == 0).then_some(stamp)
            };
            let (reused, skipped) =
                paths.reusable(rows.iter().map(|row| bytes(row.text[1])), disk);
            let batch: Vec<_> = reused
                .into_iter()
                .map(|(at, Stamp { mtime_ns, size })| {
                    let [_, path, sha256] = rows[at].text;
                    HashRow {
                        text: [project, path, sha256],
                        mtime_ns,
                        size,
                    }
                })
                .collect();
            let restamped = batch.len() as c_int;
            if restamped > 0 && (ops.save)(data, batch.as_ptr(), restamped) != 0
            {
                return 2;
            }
            counts.write(Counts {
                restamped,
                changed: paths.changed.len() as c_int,
                skipped: skipped as c_int,
            });
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists<'a>(changed: &'a str, untracked: &'a str) -> Lists<'a> {
        Lists {
            changed: changed.as_bytes(),
            untracked: untracked.as_bytes(),
            tracked: "a.rs\0b.rs\0café.rs\0.codebase-memory/x\0".as_bytes(),
        }
    }

    /// The positions of the reused rows and the number of missing files.
    fn reused(lists: &Lists, rows: &[&str]) -> (Vec<usize>, usize) {
        let paths = Paths::new(lists).unwrap();
        let (reused, skipped) =
            paths.reusable(rows.iter().map(|row| row.as_bytes()), |path| {
                (path != b"b.rs").then_some(Stamp {
                    mtime_ns: 5,
                    size: 9,
                })
            });
        (reused.into_iter().map(|(at, _)| at).collect(), skipped)
    }

    #[test]
    fn only_unchanged_files_of_the_commit_are_reused() {
        let rows = ["a.rs", "ignored.rs", "b.rs", "café.rs"];
        assert_eq!(reused(&lists("", ""), &rows), (vec![0, 3], 1));
        assert_eq!(reused(&lists("a.rs\0", ""), &rows), (vec![3], 1));
        assert_eq!(reused(&lists("", "café.rs\0"), &rows), (vec![0], 1));
        assert_eq!(reused(&lists("b.rs\0", ""), &rows), (vec![0, 3], 0));
    }

    #[test]
    fn rows_of_mori_itself_are_left_alone() {
        assert_eq!(reused(&lists("", ""), &[".codebase-memory/x"]), (vec![], 0));
    }

    #[test]
    fn a_list_that_is_cut_off_is_refused() {
        for cut in ["a.rs", "a.rs\0b.r"] {
            assert!(Paths::new(&lists(cut, "")).is_none());
            assert!(Paths::new(&lists("", cut)).is_none());
            let tracked = cut.as_bytes();
            assert!(
                Paths::new(&Lists {
                    tracked,
                    ..lists("", "")
                })
                .is_none()
            );
        }
        let paths = Paths::new(&lists("a.rs\0\0b.rs\0", "a.rs\0")).unwrap();
        assert_eq!(paths.changed.len(), 2);
    }
}
