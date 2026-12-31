//! Whether an exported index is known to match a clean checkout of one commit.
//!
//! Only then may an import reuse its rows instead of reading every file again.
//! Any doubt withholds the mark, and the reason is reported.

/// Mori's own rows and files. They are no files of the project.
const OWN_FOLDER: &[u8] = b".codebase-memory/";

/// The id of a Git object, SHA-1 or SHA-256. Ids read from a project go into
/// Git commands, so nothing else may pass.
fn is_object_id(id: &[u8]) -> bool {
    matches!(id.len(), 40 | 64) && id.iter().all(u8::is_ascii_hexdigit)
}

fn is_own_row(path: &[u8]) -> bool {
    path.starts_with(OWN_FOLDER)
}

/// The modification time and size of a file.
#[derive(Clone, Copy)]
struct Stamp {
    mtime_ns: i64,
    size: i64,
}

/// One file as the index stored it.
struct Row<'a> {
    path: &'a [u8],
    stamp: Stamp,
}

/// Why the index does not match a clean checkout, or None if it does. `disk`
/// gives the stamp of a file, or the reason why there is none.
fn blocker<'a, R: IntoIterator<Item = Row<'a>>>(
    commit: &[u8],
    tree_is_clean: impl FnOnce() -> bool,
    rows: impl FnOnce() -> Result<R, Vec<u8>>,
    mut disk: impl FnMut(&[u8]) -> Result<Stamp, &'static str>,
) -> Option<Vec<u8>> {
    if commit.is_empty() {
        return Some(b"head_unresolved".to_vec());
    }
    if !is_object_id(commit) {
        return Some(b"head_not_hex_oid".to_vec());
    }
    if !tree_is_clean() {
        return Some(b"tree_not_clean".to_vec());
    }
    let differs = |detail: &[&[u8]]| {
        let mut reason = b"db_hashes_differ_from_disk ".to_vec();
        reason.extend(detail.concat());
        Some(reason)
    };
    let rows = match rows() {
        Ok(rows) => rows,
        Err(detail) => return differs(&[&detail]),
    };
    for Row {
        path,
        stamp: stored,
    } in rows
    {
        if is_own_row(path) {
            continue;
        }
        let reason = match disk(path) {
            Err(reason) => reason.to_owned(),
            Ok(disk) if disk.size != stored.size => {
                stamps("size_differs", stored, disk)
            }
            Ok(disk) if disk.mtime_ns != stored.mtime_ns => {
                stamps("mtime_differs", stored, disk)
            }
            Ok(_) => continue,
        };
        return differs(&[b"path=", path, b" reason=", reason.as_bytes()]);
    }
    None
}

/// Both stamps are shown. A stale index and a stamp in another unit look the
/// same without the numbers.
fn stamps(reason: &str, stored: Stamp, disk: Stamp) -> String {
    format!(
        "{reason} stored_mtime_ns={} disk_mtime_ns={} stored_size={} \
         disk_size={}",
        stored.mtime_ns, disk.mtime_ns, stored.size, disk.size
    )
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Row, Stamp};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr::null;

    #[repr(C)]
    struct CRow {
        project: *const c_char,
        rel_path: *const c_char,
        sha256: *const c_char,
        mtime_ns: i64,
        size: i64,
    }

    #[repr(C)]
    struct Operations {
        tree_clean: unsafe extern "C" fn(*mut c_void) -> bool,
        rows: unsafe extern "C" fn(
            *mut c_void,
            *mut *const CRow,
            *mut c_int,
        ) -> c_int,
        disk: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *mut i64,
            *mut i64,
        ) -> c_int,
    }

    unsafe fn bytes<'a>(text: *const c_char) -> &'a [u8] {
        // SAFETY: The caller lends NULL or a terminated string.
        match unsafe { text.as_ref() } {
            Some(text) => unsafe { CStr::from_ptr(text) }.to_bytes(),
            None => b"",
        }
    }

    /// True if the index matches. If not, `reason` receives the cause, cut to
    /// `capacity`.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_basis(
        data: *mut c_void,
        ops: *const Operations,
        commit: *const c_char,
        project: *const c_char,
        reason: *mut c_char,
        capacity: usize,
    ) -> bool {
        // SAFETY: C lends the table, its state and the strings for this call.
        // The rows live until it ends, and `reason` has `capacity` bytes.
        unsafe {
            let ops = &*ops;
            let rows = || {
                let (mut rows, mut count) = (null(), 0);
                match (ops.rows)(data, &mut rows, &mut count) {
                    0 => Ok((0..count as usize).map(move |i| {
                        let row: &CRow = &*rows.add(i);
                        Row {
                            path: bytes(row.rel_path),
                            stamp: Stamp {
                                mtime_ns: row.mtime_ns,
                                size: row.size,
                            },
                        }
                    })),
                    1 => Err(b"store_unreadable".to_vec()),
                    _ => {
                        Err([b"file_hashes_unreadable project=", bytes(project)]
                            .concat())
                    }
                }
            };
            let disk = |path: &[u8]| {
                let mut stamp = Stamp {
                    mtime_ns: 0,
                    size: 0,
                };
                let path = CString::new(path).unwrap_or_default();
                match (ops.disk)(
                    data,
                    path.as_ptr(),
                    &mut stamp.mtime_ns,
                    &mut stamp.size,
                ) {
                    0 => Ok(stamp),
                    1 => Err("path_too_long"),
                    _ => Err("not_a_readable_regular_file"),
                }
            };
            let clean = || (ops.tree_clean)(data);
            let found = super::blocker(bytes(commit), clean, rows, disk);
            if let Some(room) = capacity.checked_sub(1) {
                let text = found.as_deref().unwrap_or_default();
                let len = text.len().min(room);
                reason.copy_from_nonoverlapping(text.as_ptr().cast(), len);
                reason.add(len).write(0);
            }
            found.is_none()
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_is_object_id(
        id: *const c_char,
    ) -> bool {
        // SAFETY: C lends NULL or a terminated string.
        super::is_object_id(unsafe { bytes(id) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_is_own_row(
        path: *const c_char,
    ) -> bool {
        // SAFETY: C lends NULL or a terminated string.
        super::is_own_row(unsafe { bytes(path) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &[u8] = b"0123456789abcdefABCDEF012345678901234567";

    /// The answer for an index with `paths`, all stored with time 5 and size 9.
    fn reason(
        commit: &[u8],
        clean: bool,
        paths: Result<&[&'static str], &str>,
        disk: Result<(i64, i64), &'static str>,
    ) -> Option<String> {
        let found = blocker(
            commit,
            || clean,
            || {
                let paths = paths.map_err(|e| e.as_bytes().to_vec())?;
                Ok(paths.iter().map(|path| Row {
                    path: path.as_bytes(),
                    stamp: Stamp {
                        mtime_ns: 5,
                        size: 9,
                    },
                }))
            },
            |_| disk.map(|(mtime_ns, size)| Stamp { mtime_ns, size }),
        );
        found.map(|reason| String::from_utf8(reason).unwrap())
    }

    #[test]
    fn the_first_doubt_is_reported() {
        let files: Result<&[&'static str], &str> = Ok(&["a.rs"]);
        let same = Ok((5, 9));
        assert_eq!(reason(COMMIT, true, files, same), None);
        assert_eq!(reason(COMMIT, true, Ok(&[]), Err("none")), None);
        for (commit, clean, rows, disk, expected) in [
            (&b""[..], false, files, same, "head_unresolved"),
            (&b"$(touch x)"[..], false, files, same, "head_not_hex_oid"),
            (COMMIT, false, Err("x"), same, "tree_not_clean"),
            (
                COMMIT,
                true,
                Err("store_unreadable"),
                same,
                "db_hashes_differ_from_disk store_unreadable",
            ),
            (
                COMMIT,
                true,
                files,
                Err("path_too_long"),
                "db_hashes_differ_from_disk path=a.rs reason=path_too_long",
            ),
            (
                COMMIT,
                true,
                files,
                Ok((6, 8)),
                "db_hashes_differ_from_disk path=a.rs reason=size_differs \
                 stored_mtime_ns=5 disk_mtime_ns=6 stored_size=9 disk_size=8",
            ),
            (
                COMMIT,
                true,
                files,
                Ok((6, 9)),
                "db_hashes_differ_from_disk path=a.rs reason=mtime_differs \
                 stored_mtime_ns=5 disk_mtime_ns=6 stored_size=9 disk_size=9",
            ),
        ] {
            let found = reason(commit, clean, rows, disk);
            assert_eq!(found.as_deref(), Some(expected));
        }
    }

    #[test]
    fn rows_of_mori_itself_are_not_compared() {
        let own = Ok(&[".codebase-memory/.semantic-input/x"][..]);
        assert_eq!(reason(COMMIT, true, own, Err("none")), None);
        let near = Ok(&[".codebase-memory-notes/x"][..]);
        assert!(reason(COMMIT, true, near, Err("none")).is_some());
    }

    #[test]
    fn only_full_hex_ids_are_object_ids() {
        assert!(is_object_id(COMMIT) && is_object_id(&[b'f'; 64]));
        for id in [&COMMIT[1..], &[b'0'; 41], &[b'g'; 40], b""] {
            assert!(!is_object_id(id));
        }
    }
}
