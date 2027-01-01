//! Finds the settings files of a project. They belong to the inputs of an index
//! even if the index does not hold them, because they decide how others resolve.

const MAX_DEPTH: usize = 64;
/// C reads paths into buffers of this size, with the zero at the end.
const PATH_CAPACITY: usize = 4096;
pub(crate) const FAILED: i32 = -1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Folder,
    File,
    /// A link, a socket and the like.
    Other,
}

pub(crate) struct Entry {
    pub(crate) name: Vec<u8>,
    /// The listing alone shows that this is no folder.
    pub(crate) is_surely_no_folder: bool,
}

/// What the walk needs from the disk and from the run.
pub(crate) trait Project {
    type Folder: Iterator<Item = Entry>;

    fn open(&self, path: &[u8]) -> Option<Self::Folder>;
    /// `None` if nobody can tell.
    fn kind(&self, path: &[u8]) -> Option<Kind>;
    /// An error stops the walk, such as a run that is cancelled.
    fn checkpoint(&self) -> Result<(), i32>;
    fn is_setting(&self, folder: &[u8], name: &[u8]) -> bool;
    fn skips_folder(&self, name: &[u8], path: &[u8]) -> bool;
    /// Whether the run goes on without this folder.
    fn is_closed(&self, full: &[u8]) -> bool;
    /// Whether the run goes on without this file.
    fn is_left_out(&self, name: &[u8], full: &[u8]) -> bool;
    fn add(&mut self, path: &[u8], full: &[u8]) -> Result<(), i32>;
}

fn join(folder: &[u8], name: &[u8]) -> Result<Vec<u8>, i32> {
    let path = [folder, b"/", name].concat();
    if path.len() < PATH_CAPACITY {
        Ok(path)
    } else {
        Err(FAILED)
    }
}

/// `full` is the folder on disk, `folder` its path in the project.
pub(crate) fn walk<P: Project>(
    project: &mut P,
    full: &[u8],
    folder: &[u8],
    depth: usize,
) -> Result<(), i32> {
    if depth >= MAX_DEPTH {
        return Ok(());
    }
    let Some(entries) = project.open(full) else {
        // A closed folder has no settings to give, but the project must open.
        return if depth == 0 { Err(FAILED) } else { Ok(()) };
    };
    for entry in entries {
        project.checkpoint()?;
        let name = entry.name.as_slice();
        if name == b"." || name == b".." {
            continue;
        }
        let full = join(full, name)?;
        let path = if folder.is_empty() {
            name.to_vec()
        } else {
            join(folder, name)?
        };
        // Do not ask for the kind without need. On Windows that fails for some
        // names, such as `nul` or one with a dot at its end.
        let is_setting = project.is_setting(folder, name);
        if !is_setting && entry.is_surely_no_folder {
            continue;
        }
        match project.kind(&full).ok_or(FAILED)? {
            Kind::Folder
                if !project.skips_folder(name, &path)
                    && !project.is_closed(&full) =>
            {
                walk(project, &full, &path, depth + 1)?;
            }
            Kind::File if is_setting && !project.is_left_out(name, &full) => {
                project.add(&path, &full)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether the path is one of these folders or lies in one.
fn is_within(path: &[u8], folders: &[&[u8]]) -> bool {
    folders.iter().any(|folder| {
        !folder.is_empty()
            && path
                .strip_prefix(*folder)
                .is_some_and(|rest| matches!(rest.first(), None | Some(b'/')))
    })
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Entry, Kind, Project};
    use crate::delta_rows_ffi::bytes;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr::NonNull;

    const MODE_FULL: c_int = 0;

    /// `cbm_dirent_t`.
    #[repr(C)]
    struct NativeEntry {
        name: [c_char; 1024],
        is_folder: bool,
        kind: u8,
    }

    /// `cbm_path_info_t`.
    #[derive(Default)]
    #[repr(C)]
    struct PathInfo {
        is_regular: bool,
        is_folder: bool,
        is_link: bool,
        size: i64,
        mtime_ns: i64,
    }

    /// Adds a file to the manifest in `context`.
    type Add = unsafe extern "C" fn(
        context: *mut c_void,
        path: *const c_char,
        full: *const c_char,
    ) -> c_int;

    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        fn cbm_opendir(path: *const c_char) -> *mut c_void;
        fn cbm_readdir(folder: *mut c_void) -> *const NativeEntry;
        fn cbm_closedir(folder: *mut c_void);
        fn cbm_path_info_utf8(path: *const c_char, out: *mut PathInfo) -> c_int;
        fn cbm_should_skip_dir(name: *const c_char, mode: c_int) -> bool;
        fn cbm_pipeline_frozen_checkpoint(pipeline: *mut c_void) -> c_int;
    }

    fn c_text(text: &[u8]) -> CString {
        CString::new(text).expect("a C path holds no interior NUL")
    }

    struct Folder(NonNull<c_void>);

    impl Iterator for Folder {
        type Item = Entry;

        fn next(&mut self) -> Option<Entry> {
            // SAFETY: The folder is open. The entry lives until the next read,
            // and C terminates its name.
            unsafe {
                let entry = cbm_readdir(self.0.as_ptr()).as_ref()?;
                // On Unix, kind 0 says that the listing does not know.
                let is_known = cfg!(windows) || entry.kind != 0;
                Some(Entry {
                    name: CStr::from_ptr(entry.name.as_ptr())
                        .to_bytes()
                        .to_vec(),
                    is_surely_no_folder: is_known && !entry.is_folder,
                })
            }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            // SAFETY: This is the only owner of the open folder.
            unsafe { cbm_closedir(self.0.as_ptr()) };
        }
    }

    struct Native<'a> {
        excluded: Vec<&'a [u8]>,
        /// Null in an ordinary run.
        frozen: *mut c_void,
        add: Add,
        context: *mut c_void,
    }

    impl Project for Native<'_> {
        type Folder = Folder;

        fn open(&self, path: &[u8]) -> Option<Folder> {
            // SAFETY: The path is terminated.
            let folder = unsafe { cbm_opendir(c_text(path).as_ptr()) };
            NonNull::new(folder).map(Folder)
        }

        fn kind(&self, path: &[u8]) -> Option<Kind> {
            let mut info = PathInfo::default();
            // SAFETY: The path is terminated and `info` is writable.
            let status =
                unsafe { cbm_path_info_utf8(c_text(path).as_ptr(), &mut info) };
            (status == 0).then_some(if info.is_link {
                Kind::Other
            } else if info.is_folder {
                Kind::Folder
            } else if info.is_regular {
                Kind::File
            } else {
                Kind::Other
            })
        }

        fn checkpoint(&self) -> Result<(), i32> {
            // SAFETY: C retains the pipeline for this walk, or it is null.
            match unsafe { cbm_pipeline_frozen_checkpoint(self.frozen) } {
                0 => Ok(()),
                status => Err(status),
            }
        }

        fn is_setting(&self, folder: &[u8], name: &[u8]) -> bool {
            crate::settled_manifest::is_control(folder, name)
        }

        fn skips_folder(&self, name: &[u8], path: &[u8]) -> bool {
            let name = c_text(name);
            // SAFETY: The name is terminated.
            let skips = unsafe { cbm_should_skip_dir(name.as_ptr(), MODE_FULL) };
            skips || super::is_within(path, &self.excluded)
        }

        fn is_closed(&self, full: &[u8]) -> bool {
            self.frozen.is_null()
                && crate::settings::ffi::path(&c_text(full))
                    .is_some_and(crate::file_access::is_folder_denied)
        }

        fn is_left_out(&self, name: &[u8], full: &[u8]) -> bool {
            self.frozen.is_null()
                && !crate::file_access::is_ignore_file(name)
                && crate::settings::ffi::path(&c_text(full))
                    .is_some_and(crate::file_access::is_denied)
        }

        fn add(&mut self, path: &[u8], full: &[u8]) -> Result<(), i32> {
            let (path, full) = (c_text(path), c_text(full));
            // SAFETY: C retains the context for this walk.
            match unsafe {
                (self.add)(self.context, path.as_ptr(), full.as_ptr())
            } {
                0 => Ok(()),
                status => Err(status),
            }
        }
    }

    /// Calls `add` for each settings file below `root`. Returns 0, or the
    /// status that stopped the walk. `frozen` is null in an ordinary run.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_walk_settings(
        root: *const c_char,
        excluded: *const *const c_char,
        excluded_count: c_int,
        frozen: *mut c_void,
        context: *mut c_void,
        add: Add,
    ) -> c_int {
        let count = usize::try_from(excluded_count).unwrap_or(0);
        let excluded = if excluded.is_null() {
            &[][..]
        } else {
            // SAFETY: C lends this many paths for the call.
            unsafe { std::slice::from_raw_parts(excluded, count) }
        };
        let mut project = Native {
            // SAFETY: C lends the paths for the call. A null one is empty.
            excluded: excluded.iter().map(|&p| unsafe { bytes(p) }).collect(),
            frozen,
            add,
            context,
        };
        // SAFETY: C lends the root for the call.
        let root = unsafe { bytes(root) };
        super::walk(&mut project, root, b"", 0).err().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Folders and their entries. A name with `/` at its end is a folder.
    #[derive(Default)]
    struct Fake {
        folders: HashMap<Vec<u8>, Vec<&'static str>>,
        unknown: &'static str,
        closed: &'static str,
        entries_left: std::cell::Cell<Option<usize>>,
        found: Vec<String>,
    }

    impl Project for Fake {
        type Folder = std::vec::IntoIter<Entry>;

        fn open(&self, path: &[u8]) -> Option<Self::Folder> {
            let names = self.folders.get(path)?;
            let entries = names.iter().map(|name| Entry {
                name: name.trim_end_matches(['/', '@']).into(),
                is_surely_no_folder: !name.ends_with('/'),
            });
            Some(entries.collect::<Vec<_>>().into_iter())
        }
        fn kind(&self, path: &[u8]) -> Option<Kind> {
            let name = path.rsplit(|&b| b == b'/').next()?;
            assert_ne!(name, b"nul", "asked without need");
            let parent = &path[..path.len() - name.len() - 1];
            let name = std::str::from_utf8(name).unwrap();
            let listed = &self.folders[parent];
            (name != self.unknown).then_some(
                if listed.contains(&format!("{name}/").as_str()) {
                    Kind::Folder
                } else if listed.contains(&format!("{name}@").as_str()) {
                    Kind::Other
                } else {
                    Kind::File
                },
            )
        }
        fn checkpoint(&self) -> Result<(), i32> {
            match self.entries_left.get() {
                Some(0) => Err(-9),
                left => {
                    self.entries_left.set(left.map(|left| left - 1));
                    Ok(())
                }
            }
        }
        fn is_setting(&self, _: &[u8], name: &[u8]) -> bool {
            name == b"go.mod"
        }
        fn skips_folder(&self, name: &[u8], path: &[u8]) -> bool {
            name == b"vendor" || is_within(path, &[b"a/out", b""])
        }
        fn is_closed(&self, full: &[u8]) -> bool {
            full == self.closed.as_bytes()
        }
        fn is_left_out(&self, _: &[u8], full: &[u8]) -> bool {
            full == self.closed.as_bytes()
        }
        fn add(&mut self, path: &[u8], _: &[u8]) -> Result<(), i32> {
            self.found.push(String::from_utf8(path.to_vec()).unwrap());
            Ok(())
        }
    }

    fn fake(folders: &[(&str, &[&'static str])]) -> Fake {
        Fake {
            folders: folders
                .iter()
                .map(|(path, names)| (path.as_bytes().to_vec(), names.to_vec()))
                .collect(),
            ..Fake::default()
        }
    }

    fn found(mut project: Fake) -> Result<Vec<String>, i32> {
        walk(&mut project, b"/p", b"", 0).map(|()| project.found)
    }

    #[test]
    fn finds_settings_in_every_open_folder() {
        let project = || {
            fake(&[
                (
                    "/p",
                    &[".", "..", "nul", "go.mod", "a/", "vendor/", "shut/"],
                ),
                ("/p/a", &["go.mod", "out/", "outer/", "link@"]),
                ("/p/a/out", &["go.mod"]),
                ("/p/a/outer", &["go.mod"]),
                ("/p/vendor", &["go.mod"]),
            ])
        };
        let all = ["go.mod", "a/go.mod", "a/outer/go.mod"];
        assert_eq!(found(project()).unwrap(), all);
        let closed = Fake {
            closed: "/p/a/go.mod",
            ..project()
        };
        assert_eq!(found(closed).unwrap(), ["go.mod", "a/outer/go.mod"]);
        // It can list this folder, but nobody can tell what is in it.
        let closed = Fake {
            closed: "/p/a",
            unknown: "outer",
            ..project()
        };
        assert_eq!(found(closed).unwrap(), ["go.mod"]);
        let unknown = Fake {
            unknown: "outer",
            ..project()
        };
        assert_eq!(found(unknown), Err(FAILED));
        let cancelled = Fake {
            entries_left: Some(4).into(),
            ..project()
        };
        assert_eq!(found(cancelled), Err(-9));
    }

    #[test]
    fn a_setting_that_is_a_link_or_a_folder_does_not_count() {
        let project = fake(&[("/p", &["go.mod@"])]);
        assert_eq!(found(project).unwrap(), [""; 0]);
        let project = fake(&[("/p", &["go.mod/"]), ("/p/go.mod", &[])]);
        assert_eq!(found(project).unwrap(), [""; 0]);
    }

    #[test]
    fn the_project_folder_must_open() {
        assert_eq!(found(fake(&[])), Err(FAILED));
    }

    #[test]
    fn stops_at_the_depth_limit_and_at_a_long_path() {
        let mut project = Fake::default();
        let mut path = b"/p".to_vec();
        for _ in 0..MAX_DEPTH + 2 {
            project.folders.insert(path.clone(), vec!["go.mod", "d/"]);
            path.extend(b"/d");
        }
        assert_eq!(found(project).unwrap().len(), MAX_DEPTH);
        let name = [b'x'; PATH_CAPACITY - 4];
        assert!(join(b"/p", &name).is_ok());
        assert_eq!(join(b"/pp", &name), Err(FAILED));
    }
}
