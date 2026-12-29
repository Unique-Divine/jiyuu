//! C symbols the Unix checks reference, defined for pure-Rust test builds
//! that link no C.

use std::ffi::{c_char, c_int};

/// As `foundation/macos_acl.c`.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "C" fn cbm_macos_extended_acl_fd_is_empty(fd: c_int) -> bool {
    use std::ffi::c_void;
    use std::io;

    const ACL_TYPE_EXTENDED: c_int = 0x100;
    const ACL_FIRST_ENTRY: c_int = 0;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_get_entry(
            acl: *mut c_void,
            entry_id: c_int,
            entry: *mut *mut c_void,
        ) -> c_int;
        fn acl_free(object: *mut c_void) -> c_int;
    }

    let errno = || io::Error::last_os_error().raw_os_error();
    // SAFETY: the call reads the ACL of a descriptor number and allocates.
    let acl = unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        // Some filesystems report an object with no ACL this way.
        return fd >= 0 && errno() == Some(libc::ENOENT);
    }
    let mut entry = std::ptr::null_mut();
    // SAFETY: acl is live until acl_free, and entry is writable.
    let found = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) };
    let error = errno();
    // SAFETY: acl_get_fd_np allocated acl, and nothing uses it afterwards.
    let freed = unsafe { acl_free(acl) } == 0;
    // An empty ACL has no first entry, which Darwin reports as EINVAL.
    found == -1 && error == Some(libc::EINVAL) && freed
}

#[cfg(not(target_os = "macos"))]
#[unsafe(no_mangle)]
extern "C" fn cbm_macos_extended_acl_fd_is_empty(fd: c_int) -> bool {
    fd >= 0
}

// The logger is C. Without it the warning goes nowhere; the test that reads
// it needs feature `c-backend`.
#[unsafe(no_mangle)]
extern "C" fn cbm_log_activation_ancestor_group_writable(
    _path: *const c_char,
    _mode: *const c_char,
) {
}
