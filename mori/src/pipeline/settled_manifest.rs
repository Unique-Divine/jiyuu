//! Whether an index can be published although some of its input files changed
//! while it was built, and what the manifest then says about them.

use std::collections::HashMap;

/// Package files: they decide how imports in other files resolve.
const PACKAGES: [&[u8]; 11] = [
    b"package.json",
    b"go.mod",
    b"Cargo.toml",
    b"pyproject.toml",
    b"composer.json",
    b"pubspec.yaml",
    b"pom.xml",
    b"build.gradle",
    b"build.gradle.kts",
    b"mix.exs",
    b"Package.swift",
];

/// The start of the paths that stand for an input which is not a file.
const VIRTUAL: &[u8] = b".codebase-memory/.semantic-input/";
const GIT_CONTEXT: &[u8] = b".codebase-memory/.semantic-input/git-context-v1";
/// A folder with a longer path is not judged.
const MAX_FOLDER: usize = 4096;

/// Whether the file is a setting that the manifest lists even if it is not
/// indexed. An ignore file of an image decides which files the image holds.
pub(crate) fn is_control(folder: &[u8], name: &[u8]) -> bool {
    let of_project: [&[u8]; 2] = [b".cbmignore", b".codebase-memory.json"];
    name == b".gitignore"
        || folder.is_empty() && of_project.contains(&name)
        || PACKAGES.contains(&name)
        || name.ends_with(b".gemspec")
        || name.ends_with(b".dockerignore")
}

/// Whether the file decides how other files resolve, or which are indexed.
pub(crate) fn is_setting(path: &[u8]) -> bool {
    let slash = path.iter().rposition(|&b| b == b'/');
    let (folder, name) = match slash {
        Some(at) => (&path[..at], &path[at + 1..]),
        None => (&b""[..], path),
    };
    let aliases: [&[u8]; 2] = [b"tsconfig.json", b"jsconfig.json"];
    is_control(folder, name) || aliases.contains(&name)
}

/// Whether this file may change during a run. A setting may not: the run can
/// have mixed two states of the files that depend on it.
fn may_move(path: &[u8], fixed: &[&[u8]]) -> bool {
    let folder = path.iter().rposition(|&b| b == b'/').unwrap_or(0);
    folder < MAX_FOLDER
        && !path.starts_with(VIRTUAL)
        && !is_setting(path)
        && !fixed.contains(&path)
}

/// Path and digest of an input.
type Input<'a> = (&'a [u8], &'a [u8]);

struct Settled {
    /// For each input from before the run, whether it is another one now.
    moved: Vec<bool>,
    /// New files are not in the manifest, so that the next run finds them.
    added: usize,
}

/// `None` if a file changed that may not.
fn settle(
    before: &[Input],
    after: &[Input],
    fixed: &[&[u8]],
) -> Option<Settled> {
    let old: HashMap<_, _> = before.iter().copied().collect();
    let new: HashMap<_, _> = after.iter().copied().collect();
    let mut added = 0;
    for (path, _) in after.iter().filter(|(path, _)| !old.contains_key(path)) {
        may_move(path, fixed).then_some(())?;
        added += 1;
    }
    let moved = before.iter().map(|(path, digest)| {
        let moved = new.get(path) != Some(digest);
        (!moved || *path == GIT_CONTEXT || may_move(path, fixed))
            .then_some(moved)
    });
    let moved = moved.collect::<Option<_>>()?;
    Some(Settled { moved, added })
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::abi_rows::{OwnedString, Rows, write_optional};
    use crate::delta_rows_ffi::bytes;
    use crate::index_manifest::{FileHash, cbm_pipeline_free_semantic_manifest};
    use std::collections::HashSet;
    use std::ffi::{CStr, CString, c_char, c_int};

    /// The digest of an input that changed. No file has it, so the next run
    /// reads the file again, also if the change was undone by then.
    const MOVED: &CStr =
        c"0000000000000000000000000000000000000000000000000000000000000000";

    /// `folder` can be null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_manifest_control_name(
        folder: *const c_char,
        name: *const c_char,
    ) -> bool {
        // SAFETY: C lends both texts for this call.
        unsafe { super::is_control(bytes(folder), bytes(name)) }
    }

    unsafe fn list<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
        match usize::try_from(count) {
            Ok(count) if count > 0 && !rows.is_null() => {
                // SAFETY: C lends `count` rows for this call.
                unsafe { std::slice::from_raw_parts(rows, count) }
            }
            _ => &[],
        }
    }

    unsafe fn inputs(rows: &[FileHash]) -> Vec<super::Input<'_>> {
        // SAFETY: the owner of the rows keeps their strings.
        let text = |row: &FileHash| unsafe {
            (bytes(row.relative_path), bytes(row.sha256))
        };
        rows.iter().map(text).collect()
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_is_setting(path: *const c_char) -> bool {
        // SAFETY: C lends the text for this call.
        super::is_setting(unsafe { bytes(path) })
    }

    /// Whether a file lost its read permission during the run. The run may have
    /// dropped its functions without reading the new ones.
    unsafe fn lost_permission(
        root: *const c_char,
        before: &[FileHash],
        after: &[super::Input],
    ) -> bool {
        if root.is_null() {
            return false;
        }
        let after: HashSet<_> = after.iter().map(|&(path, _)| path).collect();
        // SAFETY: C lends the root and the rows for this call.
        let root = unsafe { bytes(root) };
        before
            .iter()
            .map(|row| unsafe { bytes(row.relative_path) })
            .filter(|path| !after.contains(path))
            .any(|path| {
                CString::new([root, b"/", path].concat()).is_ok_and(|path| {
                    crate::settings::ffi::path(&path)
                        .is_some_and(crate::file_access::is_denied)
                })
            })
    }

    /// The number of inputs that changed, with the rows to store in `fresh`,
    /// or -1 with `fresh` as it was. `root` is the folder of the project.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_settle_manifest(
        root: *const c_char,
        baseline: *const FileHash,
        baseline_count: c_int,
        fresh: *mut *mut FileHash,
        fresh_count: *mut c_int,
        fixed: *const *const c_char,
        fixed_count: c_int,
    ) -> c_int {
        // SAFETY: C lends both manifests and the paths for this call.
        let (before, settled) = unsafe {
            let before = list(baseline, baseline_count);
            let after = inputs(list(*fresh, *fresh_count));
            if lost_permission(root, before, &after) {
                return -1;
            }
            let fixed = list(fixed, fixed_count);
            let fixed: Vec<_> = fixed.iter().map(|&path| bytes(path)).collect();
            (before, super::settle(&inputs(before), &after, &fixed))
        };
        let Some(settled) = settled else {
            return -1;
        };
        let mut rows = Rows::new(cbm_pipeline_free_semantic_manifest);
        for (row, &moved) in before.iter().zip(&settled.moved) {
            let copy = || {
                // SAFETY: the owner of the rows keeps their strings.
                let text =
                    |text| OwnedString::copy(unsafe { CStr::from_ptr(text) });
                let (project, path) =
                    (text(row.project)?, text(row.relative_path)?);
                let digest = if moved { MOVED.as_ptr() } else { row.sha256 };
                let digest = text(digest)?;
                Ok(FileHash {
                    project: project.into_raw(),
                    relative_path: path.into_raw(),
                    sha256: digest.into_raw(),
                    ..*row
                })
            };
            if rows.push(baseline_count, copy).is_err() {
                return -1;
            }
        }
        let (rows, count) = rows.into_raw();
        // SAFETY: C owns the rows in `fresh` and both slots.
        unsafe {
            cbm_pipeline_free_semantic_manifest(*fresh, *fresh_count);
            write_optional(fresh, rows);
            write_optional(fresh_count, count);
        }
        let moved = settled.moved.iter().filter(|&&moved| moved).count();
        c_int::try_from(moved + settled.added).unwrap_or(c_int::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_told_from_source_files() {
        for (folder, name) in [
            ("", ".cbmignore"),
            ("a/b", ".gitignore"),
            ("a", "go.mod"),
            ("a", "shop.gemspec"),
            ("a", "Dockerfile.dockerignore"),
        ] {
            assert!(is_control(folder.as_bytes(), name.as_bytes()), "{name}");
        }
        for (folder, name) in
            [("a", ".cbmignore"), ("", "go.mod.go"), ("", "main.go")]
        {
            assert!(!is_control(folder.as_bytes(), name.as_bytes()), "{name}");
        }
    }

    /// The changed inputs and the number of new files.
    fn run(before: &[Input], after: &[Input]) -> Option<(Vec<bool>, usize)> {
        settle(before, after, &[b"read.go"]).map(|s| (s.moved, s.added))
    }

    #[test]
    fn source_files_may_move_and_settings_may_not() {
        let before: [Input; 3] =
            [(b"a.go", b"1"), (GIT_CONTEXT, b"1"), (b"read.go", b"1")];
        let with = |change: Input<'static>| {
            let mut after = before.to_vec();
            after.retain(|(path, _)| *path != change.0);
            after.push(change);
            run(&before, &after)
        };
        assert_eq!(with((b"a.go", b"1")), Some((vec![false; 3], 0)));
        assert_eq!(with((b"a.go", b"2")), Some((vec![true, false, false], 0)));
        assert_eq!(
            with((GIT_CONTEXT, b"2")),
            Some((vec![false, true, false], 0))
        );
        assert_eq!(with((b"new.go", b"1")), Some((vec![false; 3], 1)));
        // The run itself read this file.
        assert_eq!(with((b"read.go", b"2")), None);
        for setting in ["go.mod", "x/.gitignore", "web/tsconfig.json"] {
            assert_eq!(with((setting.as_bytes(), b"1")), None, "{setting}");
        }
        // A file that is gone.
        assert_eq!(
            run(&before, &before[1..]),
            Some((vec![true, false, false], 0))
        );
        assert_eq!(run(&before, &before[..2]), None);
    }

    #[test]
    fn a_folder_with_a_longer_path_is_not_judged() {
        let path = |len| [vec![b'a'; len], b"/x.go".to_vec()].concat();
        assert!(may_move(&path(MAX_FOLDER - 1), &[]));
        assert!(!may_move(&path(MAX_FOLDER), &[]));
    }
}
