use super::*;
use crate::ffi_output;
use std::ffi::{CStr, c_char, c_int, c_uint};

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ConfigTarget {
    pub status: c_int,
    pub dirfd: c_int,
    pub fd: c_int,
    pub base: [c_char; 256],
    pub path: [c_char; 4096],
}

impl ConfigTarget {
    fn empty() -> Self {
        Self {
            status: -1,
            dirfd: -1,
            fd: -1,
            base: [0; 256],
            path: [0; 4096],
        }
    }

    fn from_target(target: EditTarget) -> Self {
        let mut raw = Self::empty();
        match target {
            EditTarget::Direct(path) => {
                raw.status = 0;
                copy(&mut raw.path, path.as_os_str().as_encoded_bytes());
            }
            #[cfg(unix)]
            EditTarget::Followed {
                path,
                base,
                parent,
                file,
            } => {
                use std::os::unix::io::IntoRawFd;
                raw.status = 1;
                raw.dirfd = parent.into_raw_fd();
                raw.fd = file.into_raw_fd();
                copy(&mut raw.path, path.as_os_str().as_encoded_bytes());
                copy(&mut raw.base, base.as_os_str().as_encoded_bytes());
            }
            #[cfg(windows)]
            EditTarget::Followed { .. } => {}
        }
        raw
    }
}

fn copy(buffer: &mut [c_char], bytes: &[u8]) {
    let len = bytes.len().min(buffer.len() - 1);
    for (out, byte) in buffer.iter_mut().zip(&bytes[..len]) {
        *out = *byte as c_char;
    }
    buffer[len] = 0;
}

fn path_from(value: &CStr) -> Option<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(OsStr::from_bytes(value.to_bytes())))
    }
    #[cfg(windows)]
    {
        value.to_str().ok().map(Path::new)
    }
}

unsafe fn argument<'a>(value: *const c_char) -> Option<&'a Path> {
    if value.is_null() {
        return None;
    }
    // SAFETY: C callers supply NULL or a readable terminated string.
    path_from(unsafe { CStr::from_ptr(value) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_rust_config_edit_path_follow_add_root(
    root: *const c_char,
) -> c_int {
    #[cfg(unix)]
    {
        // SAFETY: C supplies a terminated path or NULL.
        match unsafe { argument(root) } {
            Some(root) if config_edit_path_follow_add_root(root).is_ok() => 0,
            _ => -1,
        }
    }
    #[cfg(windows)]
    {
        let _ = root;
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_rust_config_edit_path_follow_clear() {
    config_edit_path_follow_clear();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_edit_target_open(
    path: *const c_char,
    target: *mut ConfigTarget,
) -> c_int {
    if target.is_null() {
        return -1;
    }
    // SAFETY: C supplies a path or NULL.
    let raw = unsafe { argument(path) }
        .and_then(|path| classify(path).ok())
        .map_or_else(ConfigTarget::empty, ConfigTarget::from_target);
    // SAFETY: target points to caller-owned storage with the header's layout.
    unsafe { ffi_output::write(target, raw) };
    raw.status
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_edit_target_close(
    target: *mut ConfigTarget,
) {
    // SAFETY: C passes NULL or a correctly initialized target.
    let Some(target) = (unsafe { target.as_mut() }) else {
        return;
    };
    #[cfg(unix)]
    {
        let errno = io::Error::last_os_error().raw_os_error().unwrap_or(0);
        for fd in [target.fd, target.dirfd] {
            if fd >= 0 {
                // SAFETY: each descriptor was transferred by the resolver.
                unsafe { libc::close(fd) };
            }
        }
        set_errno(errno);
    }
    target.fd = -1;
    target.dirfd = -1;
}

fn set_errno(error: c_int) {
    // SAFETY: the accessor returns a writable thread-local errno.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = error;
        }
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = error;
        }
        #[cfg(windows)]
        {
            unsafe extern "C" {
                fn _errno() -> *mut c_int;
            }
            *_errno() = error;
        }
    }
}

fn status(result: io::Result<()>) -> c_int {
    match result {
        Ok(()) => 0,
        Err(error) => {
            set_errno(error.raw_os_error().unwrap_or(libc::EINVAL));
            -1
        }
    }
}

#[cfg(unix)]
unsafe fn temp_args<'a>(
    target: *const ConfigTarget,
    name: *const c_char,
) -> io::Result<(&'a ConfigTarget, &'a CStr)> {
    // SAFETY: the caller supplies a valid initialized target or NULL.
    let target = unsafe { target.as_ref() }
        .filter(|target| target.status == 1 && target.dirfd >= 0)
        .ok_or_else(invalid)?;
    if name.is_null() {
        return Err(invalid());
    }
    // SAFETY: the caller supplies a readable terminated name.
    let name = unsafe { CStr::from_ptr(name) };
    if name.is_empty() || name.to_bytes().contains(&b'/') {
        return Err(invalid());
    }
    Ok((target, name))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_edit_target_create_temp(
    target: *const ConfigTarget,
    name: *const c_char,
    mode: c_uint,
) -> c_int {
    #[cfg(unix)]
    {
        use std::os::unix::io::IntoRawFd;
        // SAFETY: C supplies initialized target and name arguments.
        let result = unsafe { temp_args(target, name) }
            .and_then(|(target, name)| unix::temp(target.dirfd, name, mode));
        match result {
            Ok(file) => file.into_raw_fd(),
            Err(error) => {
                set_errno(error.raw_os_error().unwrap_or(libc::EINVAL));
                -1
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = (target, name, mode);
        status(Err(invalid()))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_edit_target_commit(
    target: *const ConfigTarget,
    name: *const c_char,
) -> c_int {
    #[cfg(unix)]
    {
        // SAFETY: C supplies initialized target and name arguments.
        status(
            unsafe { temp_args(target, name) }.and_then(|(target, name)| {
                // SAFETY: the resolver terminated this base array.
                let base = unsafe { CStr::from_ptr(target.base.as_ptr()) };
                unix::commit(target.dirfd, base, name)
            }),
        )
    }
    #[cfg(windows)]
    {
        let _ = (target, name);
        status(Err(invalid()))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_config_edit_target_unlink(
    target: *const ConfigTarget,
    name: *const c_char,
) -> c_int {
    #[cfg(unix)]
    {
        // SAFETY: C supplies initialized target and name arguments.
        status(
            unsafe { temp_args(target, name) }
                .and_then(|(target, name)| unix::unlink(target.dirfd, name)),
        )
    }
    #[cfg(windows)]
    {
        let _ = (target, name);
        status(Err(invalid()))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_rust_config_edit_path_refusal(
    path: *const c_char,
    out: *mut c_char,
    size: usize,
) -> c_int {
    if out.is_null() || size == 0 {
        return 0;
    }
    // SAFETY: C supplies a terminated path or NULL, and size writable output bytes.
    let refusal = unsafe { argument(path) }.and_then(config_edit_path_refusal);
    let bytes = refusal.as_deref().unwrap_or_default().as_bytes();
    let len = bytes.len().min(size - 1);
    // SAFETY: the caller supplies writable bytes; the source and output cannot overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), len);
        out.add(len).write(0);
        ffi_output::written(out, len + 1);
    }
    i32::from(len != 0)
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
pub extern "C" fn cbm_rust_config_edit_path_set_invoking_uid_for_test(
    uid: c_uint,
    set: c_int,
) {
    #[cfg(unix)]
    unix::set_uid((set != 0).then_some(uid));
    #[cfg(windows)]
    let _ = (uid, set);
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
pub extern "C" fn cbm_rust_config_edit_path_set_identity_skew_for_test(
    set: c_int,
) {
    #[cfg(unix)]
    unix::set_identity_skew(set != 0);
    #[cfg(windows)]
    let _ = set;
}
