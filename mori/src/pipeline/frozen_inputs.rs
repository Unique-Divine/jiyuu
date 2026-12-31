//! Which inputs a frozen build accepts.

/// The most bytes of a text, its final zero byte included.
const TEXT_BYTES: usize = 4096;

fn is_absolute(path: &[u8]) -> bool {
    if cfg!(windows) {
        return matches!(path, [b'\\', b'\\', ..] | [b'/', b'/', ..])
            || matches!(path, [drive, b':', b'/' | b'\\', ..]
                if drive.is_ascii_alphabetic());
    }
    path.first() == Some(&b'/')
}

/// The full hexadecimal name of a commit, SHA-1 or SHA-256.
fn is_commit(name: &[u8]) -> bool {
    matches!(name.len(), 40 | 64) && name.iter().all(u8::is_ascii_hexdigit)
}

/// Parts separated by `/`, none of them empty, `.` or `..`.
fn is_listed_path(path: &[u8]) -> bool {
    !path.contains(&b'\\')
        && path
            .split(|&b| b == b'/')
            .all(|part| !matches!(part, b"" | b"." | b".."))
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{TEXT_BYTES, is_absolute, is_commit, is_listed_path};
    use std::ffi::{c_char, c_int, c_uint, c_void};
    use std::slice::from_raw_parts;

    /// `CBM_USERCONFIG_SOURCE_ABSENT` and `CBM_USERCONFIG_SOURCE_PRESENT`.
    const ABSENT: c_int = 1;
    const PRESENT: c_int = 2;

    const MOST_FILES: u64 = 10_000_000;
    const MOST_SOURCE_BYTES: u64 = 1 << 40;

    /// Layout of `cbm_git_context_t` in `git_context.h`.
    #[repr(C)]
    struct Git {
        is_git: bool,
        is_worktree: bool,
        is_detached: bool,
        root_exists: bool,
        input_path: *const c_char,
        worktree_root: *const c_char,
        git_dir: *const c_char,
        git_common_dir: *const c_char,
        canonical_root: *const c_char,
        branch: *const c_char,
        branch_slug: *const c_char,
        head: *const c_char,
        base: *const c_char,
    }

    /// Layout of `cbm_index_limit_u64_t` in `index_policy.h`.
    #[repr(C)]
    struct Limit {
        enabled: bool,
        value: u64,
    }

    impl Limit {
        fn is_valid(&self, most: u64) -> bool {
            !self.enabled || (1..=most).contains(&self.value)
        }
    }

    /// Layout of `cbm_index_resource_policy_t`.
    #[repr(C)]
    struct Policy {
        files: Limit,
        source_bytes: Limit,
        memory_bytes: Limit,
        duration_ms: Limit,
    }

    /// Layout of `cbm_pipeline_frozen_file_t` in `pipeline_internal.h`.
    #[repr(C)]
    struct File {
        path: *const c_char,
        language: c_uint,
    }

    /// Layout of `cbm_pipeline_frozen_inputs_t`.
    #[repr(C)]
    struct Inputs {
        source_root: *const c_char,
        candidate_db: *const c_char,
        project: *const c_char,
        config_state: c_int,
        config: *const c_void,
        config_len: usize,
        git: *const Git,
        policy: Policy,
        cancelled: *const c_void,
        files: *const File,
        file_count: usize,
        base_db: *const c_char,
    }

    unsafe extern "C" {
        fn cbm_validate_project_name(name: *const c_char) -> bool;
    }

    /// None if the text is null or too long.
    ///
    /// # Safety
    /// `text` is null, or it is terminated or has `TEXT_BYTES` bytes.
    unsafe fn text<'a>(text: *const c_char) -> Option<&'a [u8]> {
        if text.is_null() {
            return None;
        }
        let text = text.cast::<u8>();
        // SAFETY: the caller upholds it. No byte after the first zero is read.
        unsafe {
            let len = (0..TEXT_BYTES).find(|&at| *text.add(at) == 0)?;
            Some(from_raw_parts(text, len))
        }
    }

    impl Git {
        /// # Safety
        /// As for `text`.
        unsafe fn is_valid(&self) -> bool {
            let paths = [
                self.input_path,
                self.worktree_root,
                self.git_dir,
                self.git_common_dir,
            ];
            let names = [self.canonical_root, self.branch, self.branch_slug];
            // SAFETY: the caller upholds it.
            unsafe {
                self.is_git
                    && self.root_exists
                    && paths.iter().all(|&path| text(path).is_some())
                    && names.iter().all(|&name| {
                        text(name).is_some_and(|name| !name.is_empty())
                    })
                    && match (text(self.head), text(self.base)) {
                        (Some(head), Some(base)) => {
                            is_commit(head)
                                && is_commit(base)
                                && head.len() == base.len()
                        }
                        _ => false,
                    }
            }
        }
    }

    impl Inputs {
        /// # Safety
        /// As for `text`, and `files` has `file_count` entries.
        unsafe fn has_valid_files(&self, languages: c_uint) -> bool {
            if self.files.is_null() {
                return self.file_count == 0;
            }
            // C counts the files in an int.
            if self.file_count > c_int::MAX as usize {
                return false;
            }
            // SAFETY: the caller upholds it.
            unsafe { from_raw_parts(self.files, self.file_count) }
                .iter()
                .all(|file| {
                    // SAFETY: the caller upholds it.
                    unsafe { text(file.path) }.is_some_and(is_listed_path)
                        && file.language <= languages
                })
        }

        fn has_valid_config(&self) -> bool {
            match self.config_state {
                ABSENT => self.config.is_null() && self.config_len == 0,
                PRESENT => !self.config.is_null(),
                _ => false,
            }
        }
    }

    /// `languages` is `CBM_LANG_COUNT`, which stands for no language.
    ///
    /// # Safety
    /// `inputs` is null or points to inputs whose texts and files C lends.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_frozen_inputs_valid(
        inputs: *const Inputs,
        languages: c_uint,
    ) -> bool {
        // SAFETY: the caller upholds it.
        unsafe {
            let Some(inputs) = inputs.as_ref() else {
                return false;
            };
            let absolute = |path| text(path).is_some_and(is_absolute);
            absolute(inputs.source_root)
                && absolute(inputs.candidate_db)
                && text(inputs.project).is_some()
                && cbm_validate_project_name(inputs.project)
                && inputs.git.as_ref().is_some_and(|git| git.is_valid())
                && inputs.policy.files.is_valid(MOST_FILES)
                && inputs.policy.source_bytes.is_valid(MOST_SOURCE_BYTES)
                && inputs.has_valid_config()
                && inputs.has_valid_files(languages)
                && (inputs.base_db.is_null() || absolute(inputs.base_db))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_paths_have_plain_parts() {
        for good in ["a.c", "a/b.c", ".github/x", "a/..b", "a b/\u{e9}"] {
            assert!(is_listed_path(good.as_bytes()), "{good}");
        }
        for bad in ["", "/a", "a/", "a//b", ".", "./a", "a/../b", "a\\b"] {
            assert!(!is_listed_path(bad.as_bytes()), "{bad}");
        }
    }

    #[test]
    fn commits_are_full_names() {
        assert!(is_commit(&[b'a'; 40]) && is_commit(&[b'F'; 64]));
        assert!(!is_commit(&[b'a'; 41]) && !is_commit(&[b'g'; 40]));
    }

    #[test]
    fn absolute_paths_follow_the_system() {
        assert_eq!(is_absolute(b"/a"), !cfg!(windows));
        assert_eq!(is_absolute(b"C:\\a"), cfg!(windows));
        assert!(!is_absolute(b"") && !is_absolute(b"a/b"));
    }
}
