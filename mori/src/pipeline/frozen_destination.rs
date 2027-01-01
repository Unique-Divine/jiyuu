//! Where a frozen build may put its index.

fn is_separator(b: u8) -> bool {
    b == b'/' || (cfg!(windows) && b == b'\\')
}

/// Windows takes `\` for `/`, and a capital for a small letter.
fn folded(b: u8) -> u8 {
    match b {
        _ if !cfg!(windows) => b,
        b'\\' => b'/',
        _ => b.to_ascii_lowercase(),
    }
}

fn begins_with(path: &[u8], start: &[u8]) -> bool {
    path.len() >= start.len()
        && path
            .iter()
            .zip(start)
            .all(|(&a, &b)| folded(a) == folded(b))
}

fn is_same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && begins_with(a, b)
}

/// True for the folder itself too.
fn is_inside(folder: &[u8], path: &[u8]) -> bool {
    begins_with(path, folder)
        && path.get(folder.len()).is_none_or(|&next| {
            is_separator(next) || folder.last().is_some_and(|&b| is_separator(b))
        })
}

/// The folder of a file. None if the path does not end in a file name.
fn parent(path: &[u8]) -> Option<&[u8]> {
    let last = path.iter().rposition(|&b| is_separator(b))?;
    if matches!(&path[last + 1..], b"" | b"." | b"..") {
        return None;
    }
    // The separator belongs to the name of a top folder, `/` or `C:\`.
    let is_top = last == 0 || (cfg!(windows) && last == 2 && path[1] == b':');
    Some(&path[..last + usize::from(is_top)])
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{is_inside, is_same, parent};
    use std::ffi::{CStr, CString, c_char, c_int};

    // `cbm_pipeline_frozen_status_t` in `pipeline_internal.h`.
    const OK: c_int = 0;
    const INVALID: c_int = 1;
    const DEST_EXISTS: c_int = 5;
    const INPUT_CHANGED: c_int = 6;
    const IO: c_int = 10;

    const INFO_OK: c_int = 0;
    const INFO_ABSENT: c_int = -2;

    /// A database is these files.
    const TAILS: [&[u8]; 4] = [b"", b"-wal", b"-shm", b"-journal"];

    type Path = [c_char; 4096];

    #[repr(C)]
    #[derive(Default)]
    struct PathInfo {
        regular: bool,
        directory: bool,
        symlink: bool,
        size: i64,
        mtime: i64,
    }

    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        fn cbm_path_info_utf8(path: *const c_char, out: *mut PathInfo) -> c_int;
        fn cbm_canonical_path(
            path: *const c_char,
            out: *mut c_char,
            size: usize,
        ) -> c_int;
    }

    fn info(path: &CStr) -> (c_int, PathInfo) {
        let mut info = PathInfo::default();
        // SAFETY: the path is terminated and info is writable.
        let rc = unsafe { cbm_path_info_utf8(path.as_ptr(), &mut info) };
        (rc, info)
    }

    fn canonical(path: &CStr) -> Option<Path> {
        let mut out = [0; 4096];
        // SAFETY: the path is terminated and out has the size given.
        let found = unsafe {
            cbm_canonical_path(path.as_ptr(), out.as_mut_ptr(), out.len())
        };
        (found != 0).then_some(out)
    }

    fn bytes(path: &Path) -> &[u8] {
        // SAFETY: every `Path` here is a terminated text, see its makers.
        unsafe { CStr::from_ptr(path.as_ptr()) }.to_bytes()
    }

    fn is_absent(db: &CStr) -> Result<(), c_int> {
        for tail in TAILS {
            let path = CString::new([db.to_bytes(), tail].concat())
                .expect("a C text holds no zero byte");
            match info(&path).0 {
                INFO_ABSENT => {}
                INFO_OK => return Err(DEST_EXISTS),
                _ => return Err(IO),
            }
        }
        Ok(())
    }

    fn check(
        root: &CStr,
        db: &CStr,
        seen: [&mut Path; 2],
        initial: bool,
    ) -> Result<(), c_int> {
        let parent = parent(db.to_bytes()).ok_or(INVALID)?;
        let parent = CString::new(parent).expect("part of a C text");
        let infos = [info(root), info(&parent)];
        if infos.iter().any(|(rc, _)| *rc != INFO_OK) {
            return Err(IO);
        }
        if infos.iter().any(|(_, at)| !at.directory || at.symlink) {
            return Err(INVALID);
        }
        let now = [canonical(root).ok_or(IO)?, canonical(&parent).ok_or(IO)?];
        if is_inside(bytes(&now[0]), bytes(&now[1])) {
            return Err(INVALID);
        }
        for (seen, now) in seen.into_iter().zip(&now) {
            if initial {
                *seen = *now;
            } else if !is_same(bytes(seen), bytes(now)) {
                return Err(INPUT_CHANGED);
            }
        }
        is_absent(db)
    }

    /// Check the folders of a frozen build and that no index is there yet.
    /// The first call keeps the canonical folders, a later one requires them.
    ///
    /// # Safety
    /// `root` and `db` are terminated. The other two are buffers of their own,
    /// with a terminated text unless `initial`.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_frozen_directories(
        root: *const c_char,
        db: *const c_char,
        seen_root: *mut Path,
        seen_parent: *mut Path,
        initial: bool,
    ) -> c_int {
        // SAFETY: the caller upholds it.
        let (root, db, seen) = unsafe {
            (
                CStr::from_ptr(root),
                CStr::from_ptr(db),
                [&mut *seen_root, &mut *seen_parent],
            )
        };
        check(root, db, seen, initial).err().unwrap_or(OK)
    }

    /// # Safety
    /// `db` is terminated.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_frozen_absent(db: *const c_char) -> c_int {
        // SAFETY: the caller upholds it.
        is_absent(unsafe { CStr::from_ptr(db) }).err().unwrap_or(OK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_holds_itself_and_what_is_below() {
        for (folder, path, inside) in [
            ("/a", "/a", true),
            ("/a", "/a/b", true),
            ("/a", "/ab", false),
            ("/a/b", "/a", false),
            ("/", "/a", true),
            ("/a/", "/a/b", true),
            ("/A", "/a", cfg!(windows)),
            ("C:/a", "c:\\A\\b", cfg!(windows)),
        ] {
            assert_eq!(
                is_inside(folder.as_bytes(), path.as_bytes()),
                inside,
                "{folder} {path}"
            );
        }
        assert!(is_same(b"/a", b"/a") && !is_same(b"/a", b"/a/"));
    }

    #[test]
    fn the_parent_of_a_file() {
        for (path, folder) in [
            ("/a/b.db", Some("/a")),
            ("/b.db", Some("/")),
            ("/a//b.db", Some("/a/")),
            ("b.db", None),
            ("/a/", None),
            ("/a/.", None),
            ("/a/..", None),
            ("", None),
            ("C:/b.db", Some(if cfg!(windows) { "C:/" } else { "C:" })),
        ] {
            assert_eq!(
                parent(path.as_bytes()),
                folder.map(str::as_bytes),
                "{path}"
            );
        }
    }
}
