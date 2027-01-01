//! The digests by which an update tells whether an input of the index changed.

/// The size of a file and the time of its last change, in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stamp {
    size: i64,
    mtime_ns: i64,
}

#[derive(Debug, PartialEq)]
enum Fault {
    Unreadable,
    /// The file changed during both attempts.
    Raced,
}

/// Reads a file that is the same before and after. A manifest must never have
/// a digest of two states of a file, so a second change is an error.
fn read_stable<T>(
    mut stamp: impl FnMut() -> Option<Stamp>,
    mut read: impl FnMut() -> Option<T>,
) -> Result<(T, Stamp), Fault> {
    for _ in 0..2 {
        let before = stamp().ok_or(Fault::Unreadable)?;
        let content = read().ok_or(Fault::Unreadable)?;
        let after = stamp().ok_or(Fault::Unreadable)?;
        if before == after {
            return Ok((content, after));
        }
    }
    Err(Fault::Raced)
}

/// The text whose digest stands for the Git state of the project. Stored
/// indexes have such digests, so it must stay the same.
fn git_text(flags: [bool; 4], texts: [&[u8]; 4]) -> Vec<u8> {
    let flag_names = ["is_git", "is_worktree", "is_detached", "root_exists"];
    let text_names = ["branch", "branch_slug", "head_sha", "base_sha"];
    let mut out = b"cbm-semantic-git-context-v1\0".to_vec();
    for (name, flag) in flag_names.iter().zip(flags) {
        out.extend(
            [name.as_bytes(), b"\0", if flag { b"1" } else { b"0" }].concat(),
        );
    }
    for (name, text) in text_names.iter().zip(texts) {
        out.extend([name.as_bytes(), b"\0", text, b"\0"].concat());
    }
    out
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Fault, Stamp};
    use crate::delta_rows_ffi::bytes;
    use crate::ffi_output;
    use crate::settings::ffi::path;
    use crate::sha256::Sha256;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::fs::File;
    use std::io::{ErrorKind, Read};

    /// `cbm_path_info_t`.
    #[repr(C)]
    #[derive(Default)]
    struct PathInfo {
        is_regular: bool,
        is_directory: bool,
        is_symlink: bool,
        size: i64,
        mtime_ns: i64,
    }

    unsafe extern "C" {
        fn cbm_path_info_utf8(path: *const c_char, out: *mut PathInfo) -> c_int;
        fn cbm_pipeline_frozen_checkpoint(pipeline: *mut c_void) -> c_int;
    }

    /// The stamp of a file that is not a link. Other rows have stamps from the
    /// same function, which matters on Windows.
    fn stamp(file: &CStr) -> Option<Stamp> {
        let mut info = PathInfo::default();
        // SAFETY: the path is terminated, and C fills the record.
        let status = unsafe { cbm_path_info_utf8(file.as_ptr(), &mut info) };
        (status == 0 && info.is_regular && !info.is_symlink).then_some(Stamp {
            size: info.size,
            mtime_ns: info.mtime_ns,
        })
    }

    fn digest(file: &CStr, cancelled: impl Fn() -> bool) -> Option<String> {
        let mut file = File::open(path(file)?).ok()?;
        let mut hash = Sha256::new();
        // Workers run on threads with a small stack.
        let mut buffer = vec![0; 64 * 1024];
        loop {
            match file.read(&mut buffer) {
                Ok(0) => return Some(hash.hex()),
                Ok(_) if cancelled() => return None,
                Ok(len) => hash.update(&buffer[..len]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// Writes 64 characters and the end of the text.
    unsafe fn put(out: *mut c_char, hex: &str) {
        // SAFETY: the caller has room for 65 bytes.
        unsafe {
            out.copy_from_nonoverlapping(hex.as_ptr().cast(), hex.len());
            *out.add(hex.len()) = 0;
            ffi_output::written(out, hex.len() + 1);
        }
    }

    /// Returns 0, -1 if the file cannot be read, or -2 if it kept changing.
    /// `frozen` is null or the build that can be cancelled.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_hash_input(
        file: *const c_char,
        out: *mut c_char,
        mtime_ns: *mut i64,
        size: *mut i64,
        frozen: *mut c_void,
    ) -> c_int {
        if file.is_null() {
            return -1;
        }
        // SAFETY: C lends the path for this call.
        let file = unsafe { CStr::from_ptr(file) };
        // SAFETY: C keeps the pipeline during this call, and null is allowed.
        let cancelled =
            || unsafe { cbm_pipeline_frozen_checkpoint(frozen) != 0 };
        match super::read_stable(|| stamp(file), || digest(file, cancelled)) {
            Ok((hex, stamp)) => {
                // SAFETY: C lends the three slots, and `out` has 65 bytes.
                unsafe {
                    put(out, &hex);
                    ffi_output::write(mtime_ns, stamp.mtime_ns);
                    ffi_output::write(size, stamp.size);
                }
                0
            }
            Err(Fault::Unreadable) => -1,
            Err(Fault::Raced) => -2,
        }
    }

    /// Texts can be null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_git_digest(
        flags: *const bool,
        texts: *const *const c_char,
        out: *mut c_char,
    ) {
        // SAFETY: C lends four values each, and `out` has room for 65 bytes.
        unsafe {
            let texts = *texts.cast::<[*const c_char; 4]>();
            let texts = texts.map(|text| bytes(text));
            let mut hash = Sha256::new();
            hash.update(&super::git_text(*flags.cast::<[bool; 4]>(), texts));
            put(out, &hash.hex());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads with these stamps, and returns how often the file was read.
    fn run(stamps: &[Option<i64>]) -> (Result<(i32, Stamp), Fault>, i32) {
        let mut stamps = stamps
            .iter()
            .map(|time| time.map(|mtime_ns| Stamp { size: 1, mtime_ns }));
        let mut reads = 0;
        let result = read_stable(
            || stamps.next().expect("no further look"),
            || {
                reads += 1;
                Some(reads)
            },
        );
        (result, reads)
    }

    #[test]
    fn a_file_that_changes_is_read_once_more() {
        let stamp = |mtime_ns| Stamp { size: 1, mtime_ns };
        assert_eq!(run(&[Some(1), Some(1)]), (Ok((1, stamp(1))), 1));
        assert_eq!(
            run(&[Some(1), Some(2), Some(2), Some(2)]),
            (Ok((2, stamp(2))), 2)
        );
        assert_eq!(
            run(&[Some(1), Some(2), Some(2), Some(3)]),
            (Err(Fault::Raced), 2)
        );
    }

    #[test]
    fn a_file_that_is_gone_has_no_digest() {
        assert_eq!(run(&[None]), (Err(Fault::Unreadable), 0));
        assert_eq!(run(&[Some(1), None]), (Err(Fault::Unreadable), 1));
        let stamp = || {
            Some(Stamp {
                size: 1,
                mtime_ns: 1,
            })
        };
        assert_eq!(read_stable(stamp, || None::<()>), Err(Fault::Unreadable));
    }

    #[test]
    fn the_git_text_names_each_value() {
        let texts: [&[u8]; 4] = [b"main", b"", b"abc", b""];
        assert_eq!(
            git_text([true, false, false, true], texts),
            b"cbm-semantic-git-context-v1\0is_git\x001is_worktree\x000\
              is_detached\x000root_exists\x001branch\0main\0branch_slug\0\0\
              head_sha\0abc\0base_sha\0\0"
        );
    }
}
