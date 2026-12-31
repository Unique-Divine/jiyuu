//! Write a file so that a reader sees the old content or the new one.

use std::ffi::{CStr, OsString, c_int};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The step that failed, as the export reports it.
#[derive(Debug, PartialEq)]
struct Failure {
    step: &'static CStr,
    code: c_int,
}

fn at(step: &'static CStr) -> impl Fn(io::Error) -> Failure {
    move |error| Failure {
        step,
        code: error.raw_os_error().unwrap_or(0),
    }
}

/// Dropping a file hides the error with which some file systems first report
/// that the data did not arrive.
#[cfg(unix)]
fn close(file: File) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    // SAFETY: `into_raw_fd` gives up the descriptor, so it is closed once.
    match unsafe { libc::close(file.into_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(unix))]
fn close(file: File) -> io::Result<()> {
    drop(file);
    Ok(())
}

/// Write `data` beside `path` and move it into place. The temporary file is
/// always a new one. A link checked in under its name is removed, not followed.
fn replace(path: &Path, data: &[u8]) -> Result<(), Failure> {
    let mut temp = OsString::from(path);
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let file = match fs::remove_file(&temp) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => File::create_new(&temp),
    };
    install(file.map_err(at(c"open_temp"))?, &temp, path, data)
}

/// Fill `file`, which is open at `temp`, and move it to `path`.
fn install(
    mut file: File,
    temp: &Path,
    path: &Path,
    data: &[u8],
) -> Result<(), Failure> {
    let written = file
        .write_all(data)
        .map_err(at(c"write_temp"))
        .and_then(|()| close(file).map_err(at(c"close_temp")))
        .and_then(|()| fs::rename(temp, path).map_err(at(c"rename_temp")));
    if written.is_err() {
        let _ = fs::remove_file(temp);
    }
    written
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::Failure;
    use crate::settings::ffi::path;
    use std::ffi::{CStr, c_char, c_int, c_void};

    #[repr(C)]
    struct CFailure {
        step: *const c_char,
        code: c_int,
    }

    /// Returns 0 or -1. `*failure` is set on a failure.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_write_file(
        target: *const c_char,
        data: *const c_void,
        len: usize,
        failure: *mut CFailure,
    ) -> c_int {
        // SAFETY: C lends a terminated path and `len` bytes for this call, and
        // `failure` is writable.
        unsafe {
            let data = std::slice::from_raw_parts(data.cast(), len);
            let result = match path(CStr::from_ptr(target)) {
                Some(target) => super::replace(target, data),
                None => Err(Failure {
                    step: c"open_temp",
                    code: 0,
                }),
            };
            let Err(Failure { step, code }) = result else {
                return 0;
            };
            failure.write(CFailure {
                step: step.as_ptr(),
                code,
            });
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let name = format!("mori-artifact-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_file_is_created_and_replaced_without_leftovers() {
        let folder = folder("replace");
        let path = folder.join("graph.db.zst");
        for data in [&b"old and longer"[..], b"new\0", b""] {
            replace(&path, data).unwrap();
            assert_eq!(fs::read(&path).unwrap(), data);
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_names_its_step_and_removes_the_temporary_file() {
        let folder = folder("failure");
        let failure = |path: &Path| {
            let Failure { step, code } = replace(path, b"new").unwrap_err();
            (step.to_str().unwrap(), code)
        };
        let missing = folder.join("missing/file");
        assert_eq!(failure(&missing), ("open_temp", libc::ENOENT));

        let taken = folder.join("taken");
        fs::create_dir(&taken).unwrap();
        assert_eq!(failure(&taken), ("rename_temp", libc::EISDIR));
        assert!(taken.is_dir());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_temporary_file_is_always_new() {
        let folder = folder("new");
        let path = folder.join("file");
        let temp = folder.join("file.tmp");
        let other = folder.join("other");
        fs::write(&other, "other").unwrap();
        std::os::unix::fs::symlink(&other, &temp).unwrap();
        replace(&path, b"new").unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"other");
        assert!(path.symlink_metadata().unwrap().is_file());

        fs::write(&temp, "left by a stopped run").unwrap();
        replace(&path, b"newer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"newer");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_leaves_the_old_file() {
        let folder = folder("full");
        let path = folder.join("file");
        fs::write(&path, "old").unwrap();
        let temp = folder.join("file.tmp");
        fs::write(&temp, "").unwrap();
        let disk = File::options().write(true).open("/dev/full").unwrap();
        let full = Failure {
            step: c"write_temp",
            code: libc::ENOSPC,
        };
        assert_eq!(install(disk, &temp, &path, b"new"), Err(full));
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert!(!temp.exists());
        fs::remove_dir_all(folder).unwrap();
    }
}
