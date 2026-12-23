//! The path that starts this program again, for worker processes.

use std::ffi::{CStr, OsStr, c_char};
use std::path::Path;

#[cfg(unix)]
fn path(bytes: &[u8]) -> Option<&Path> {
    use std::os::unix::ffi::OsStrExt;
    Some(Path::new(OsStr::from_bytes(bytes)))
}

#[cfg(windows)]
fn path(bytes: &[u8]) -> Option<&Path> {
    std::str::from_utf8(bytes)
        .ok()
        .map(|text| Path::new(OsStr::new(text)))
}

#[cfg(unix)]
fn is_executable(bytes: &[u8]) -> bool {
    let Ok(text) = std::ffi::CString::new(bytes) else {
        return false;
    };
    // SAFETY: access reads a NUL-terminated path.
    path(bytes).is_some_and(Path::is_file)
        && unsafe { libc::access(text.as_ptr(), libc::X_OK) } == 0
}

/// `argv0` when it names a program directly: with a slash on Unix, and any
/// existing file on Windows.
fn direct(argv0: &[u8]) -> bool {
    #[cfg(unix)]
    return argv0.contains(&b'/') && is_executable(argv0);
    #[cfg(windows)]
    return !argv0.is_empty()
        && path(argv0)
            .and_then(|path| path.metadata().ok())
            .is_some_and(|file| !file.is_dir());
}

/// Look for a bare name in `PATH`.
#[cfg(unix)]
fn search(name: &[u8]) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    if name.is_empty() || name.contains(&b'/') {
        return None;
    }
    std::env::var_os("PATH")?
        .as_bytes()
        .split(|&byte| byte == b':')
        .filter(|directory| !directory.is_empty())
        .map(|directory| [directory, b"/", name].concat())
        .find(|candidate| is_executable(candidate))
}

/// The running program as the system names it. `Some(None)` means that it is
/// known and cannot be started again.
fn running() -> Option<Option<Vec<u8>>> {
    let program = std::env::current_exe().ok()?;
    #[cfg(windows)]
    return Some(Some(program.to_str()?.into()));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let program = program.as_os_str().as_bytes();
        if is_executable(program) {
            return Some(Some(program.into()));
        }
        // An installer replaced the file. On Linux this link still starts the
        // old build, the only one whose fingerprint a worker of this process
        // accepts. Elsewhere there is no such link, and starting a missing or
        // different program would be worse than reporting that there is none.
        Some(cfg!(target_os = "linux").then(|| b"/proc/self/exe".to_vec()))
    }
}

fn resolve(argv0: &[u8]) -> Option<Vec<u8>> {
    if direct(argv0) {
        return Some(argv0.into());
    }
    #[cfg(unix)]
    if let Some(found) = search(argv0) {
        return Some(found);
    }
    running().unwrap_or_else(|| Some(argv0.into()))
}

/// Resolve `argv[0]` into a path that can be started. False, with an empty
/// `out`, when there is none or it does not fit.
///
/// # Safety
/// `argv0` is NULL or a C string, and `out` is NULL or has `size` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_http_server_resolve_binary_path(
    argv0: *const c_char,
    out: *mut c_char,
    size: usize,
) -> bool {
    if out.is_null() || size == 0 {
        return false;
    }
    let argv0 = if argv0.is_null() {
        &[]
    } else {
        // SAFETY: the caller supplies a C string.
        unsafe { CStr::from_ptr(argv0) }.to_bytes()
    };
    let found = std::panic::catch_unwind(|| resolve(argv0))
        .unwrap_or_default()
        .filter(|path| !path.is_empty() && path.len() < size)
        .unwrap_or_default();
    // SAFETY: the path and its terminator fit in `out`, which argv0 does not
    // overlap any more: `found` is a copy.
    unsafe {
        std::ptr::copy_nonoverlapping(
            found.as_ptr(),
            out.cast::<u8>(),
            found.len(),
        );
        out.add(found.len()).write(0);
        crate::ffi_output::written(out, found.len() + 1);
    }
    !found.is_empty()
}

/// Nothing reads a stored path. The daemon and CLI still make this call.
#[unsafe(no_mangle)]
extern "C" fn cbm_http_server_set_binary_path(_: *const c_char) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn call(argv0: Option<&CStr>, size: usize) -> Option<String> {
        let mut out = vec![1 as c_char; size.max(1)];
        let argv0 = argv0.map_or(std::ptr::null(), CStr::as_ptr);
        // SAFETY: the buffer has at least `size` bytes.
        unsafe {
            let ok = cbm_http_server_resolve_binary_path(
                argv0,
                out.as_mut_ptr(),
                size,
            );
            let text = (size > 0)
                .then(|| CStr::from_ptr(out.as_ptr()).to_str().unwrap());
            assert_eq!(ok, text.is_some_and(|text| !text.is_empty()));
            ok.then(|| text.unwrap().into())
        }
    }

    #[test]
    fn direct_paths_then_path_then_the_running_program() {
        let own = std::env::current_exe().unwrap();
        let own = own.to_str().unwrap();
        assert_eq!(call(Some(c"/bin/sh"), 64).unwrap(), "/bin/sh");
        let found = call(Some(c"sh"), 1024).unwrap();
        assert!(found.ends_with("/sh"), "{found}");
        for argv0 in [
            None,
            Some(c""),
            Some(c"no-such-program"),
            Some(c"/no/such/program"),
            // A directory and a file without the execute bit.
            Some(c"/bin/"),
            Some(c"/etc/passwd"),
        ] {
            assert_eq!(call(argv0, 4096).unwrap(), own, "{argv0:?}");
        }
    }

    #[test]
    fn a_path_that_does_not_fit_is_refused() {
        assert_eq!(call(Some(c"/bin/sh"), 8).unwrap(), "/bin/sh");
        assert_eq!(call(Some(c"/bin/sh"), 7), None);
        assert_eq!(call(Some(c"/bin/sh"), 0), None);
    }
}
