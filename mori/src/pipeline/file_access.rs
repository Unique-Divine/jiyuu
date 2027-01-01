//! Files and folders that Mori may not read. They stay out of the index, and the rest of the
//! project goes in.

#[cfg(feature = "native-engine-abi")]
use std::ffi::CStr;
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

/// The reason in the list of files that the scan left out.
#[cfg(feature = "native-engine-abi")]
pub(crate) const NO_PERMISSION: &[u8] = b"no-permission";

/// The kind of coverage row for a file with this reason. A file that Mori may not
/// read is a gap in the index, not a file that somebody keeps out. The store
/// keeps rows of files that it does not know only if they start like this.
#[cfg(feature = "native-engine-abi")]
pub(crate) fn coverage_kind(reason: &[u8]) -> &'static CStr {
    if reason == NO_PERMISSION {
        c"not_indexed_unreadable"
    } else {
        c"not_indexed_file"
    }
}

/// Only a lack of permission counts. Another error can be gone in a moment, and
/// a file that vanishes is a change of the project.
pub(crate) fn is_denied(path: &Path) -> bool {
    File::open(path)
        .is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
}

/// Whether Mori may not list the folder, or not open what is in it.
#[cfg(feature = "native-engine-abi")]
pub(crate) fn is_folder_denied(path: &Path) -> bool {
    let denied =
        |error: std::io::Error| error.kind() == ErrorKind::PermissionDenied;
    path.read_dir().is_err_and(denied)
        || path.join(".").metadata().is_err_and(denied)
}

/// Whether the file says which files stay out. Without it, Mori would index
/// what somebody wants to keep out, so a run cannot go on.
pub(crate) fn is_ignore_file(name: &[u8]) -> bool {
    let names: [&[u8]; 2] = [b".gitignore", b".cbmignore"];
    names.contains(&name) || name.ends_with(b".dockerignore")
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::delta_rows_ffi::bytes;
    use std::ffi::{CStr, c_char};

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_file_denied(path: *const c_char) -> bool {
        // SAFETY: C lends the terminated path for this call.
        let path = unsafe { CStr::from_ptr(path) };
        crate::settings::ffi::path(path).is_some_and(super::is_denied)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_folder_denied(path: *const c_char) -> bool {
        // SAFETY: C lends the terminated path for this call.
        let path = unsafe { CStr::from_ptr(path) };
        crate::settings::ffi::path(path).is_some_and(super::is_folder_denied)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_is_ignore_file(name: *const c_char) -> bool {
        // SAFETY: C lends the text for this call.
        super::is_ignore_file(unsafe { bytes(name) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_not_a_denied_one() {
        assert!(!is_denied(Path::new("no/such/file")));
        assert!(!is_denied(Path::new("Cargo.toml")));
    }

    #[test]
    fn package_files_do_not_keep_files_out() {
        for name in [".gitignore", ".cbmignore", "api.dockerignore"] {
            assert!(is_ignore_file(name.as_bytes()), "{name}");
        }
        for name in ["go.mod", "tsconfig.json", "gitignore"] {
            assert!(!is_ignore_file(name.as_bytes()), "{name}");
        }
    }
}
