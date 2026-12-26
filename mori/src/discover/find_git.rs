//! Discovery runs Git by absolute path.
use std::ffi::{CStr, CString, c_char};
use std::ptr;

fn find_git(path: &[u8], capacity: usize) -> Option<CString> {
    let (separator, exe): (u8, &[u8]) = if cfg!(windows) {
        (b';', b"/git.exe")
    } else {
        (b':', b"/git")
    };
    for dir in path.split(|&byte| byte == separator) {
        if !(dir.starts_with(b"/") || dir.len() > 2 && dir[1] == b':')
            || dir.len() + exe.len() >= capacity
        {
            continue;
        }
        let candidate = CString::new([dir, exe].concat()).ok()?;
        // SAFETY: stat fills the local structure on success, and the path is terminated.
        unsafe {
            let mut info = std::mem::MaybeUninit::uninit();
            if libc::stat(candidate.as_ptr(), info.as_mut_ptr()) != 0
                || i64::from(info.assume_init().st_mode)
                    & i64::from(libc::S_IFMT)
                    != i64::from(libc::S_IFREG)
            {
                continue;
            }
            #[cfg(unix)]
            if libc::access(candidate.as_ptr(), libc::X_OK) != 0 {
                continue;
            }
        }
        return Some(candidate);
    }
    None
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_test_impact_find_git(
    out: *mut c_char,
    len: usize,
) -> bool {
    // SAFETY: PATH is borrowed during lookup. The caller supplies len writable bytes.
    unsafe {
        let path = libc::getenv(c"PATH".as_ptr());
        if path.is_null() || out.is_null() || len == 0 {
            return false;
        }
        let Some(git) = find_git(CStr::from_ptr(path).to_bytes(), len) else {
            *out = 0;
            return false;
        };
        ptr::copy_nonoverlapping(
            git.as_ptr(),
            out,
            git.as_bytes_with_nul().len(),
        );
        true
    }
}

#[test]
fn rejects_relative_directories_and_short_buffers() {
    assert!(find_git(b"bin:.:", 4096).is_none());
    assert!(find_git(b"/usr/bin", 12).is_none());
}
