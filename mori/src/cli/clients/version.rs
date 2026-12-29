use std::ffi::{CStr, CString, c_char, c_int};
use std::sync::atomic::{AtomicPtr, Ordering};

static VERSION: AtomicPtr<c_char> = AtomicPtr::new(c"dev".as_ptr().cast_mut());

pub fn cli_set_version(version: &str) {
    if let Ok(version) = CString::new(version) {
        // The C API returns a pointer that callers may retain after set.
        let version = Box::leak(version.into_boxed_c_str());
        VERSION.store(version.as_ptr().cast_mut(), Ordering::Release);
    }
}

pub fn cli_get_version() -> String {
    // SAFETY: the version pointer is static or remains valid by the C API contract.
    unsafe { CStr::from_ptr(cbm_cli_get_version()) }
        .to_string_lossy()
        .into_owned()
}

// c_char is u8 on aarch64 Linux and i8 on x86-64.
#[allow(clippy::unnecessary_cast)]
fn parts(version: &CStr) -> [c_int; 3] {
    let mut out = [0; 3];
    let mut cursor = version.as_ptr();
    // SAFETY: the cursor advances only within the terminated version string.
    unsafe {
        if matches!(*cursor as u8, b'v' | b'V') {
            cursor = cursor.add(1);
        }
        for output in &mut out {
            if matches!(*cursor as u8, b'-' | 0) {
                break;
            }
            let mut end = std::ptr::null_mut();
            *output = libc::strtol(cursor, &mut end, 10) as c_int;
            if *end as u8 == b'.' {
                cursor = end.add(1);
            } else {
                break;
            }
        }
    }
    out
}

fn compare(a: &CStr, b: &CStr) -> i32 {
    for (a, b) in parts(a).into_iter().zip(parts(b)) {
        if a != b {
            return a.wrapping_sub(b);
        }
    }
    i32::from(b.to_bytes().contains(&b'-'))
        - i32::from(a.to_bytes().contains(&b'-'))
}

pub fn compare_versions(a: &str, b: &str) -> i32 {
    let (Ok(a), Ok(b)) = (CString::new(a), CString::new(b)) else {
        return 0;
    };
    compare(&a, &b)
}

/// # Safety
/// The version pointer is NULL or addresses a static terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_cli_set_version(version: *const c_char) {
    if !version.is_null() {
        VERSION.store(version.cast_mut(), Ordering::Release);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cbm_cli_get_version() -> *const c_char {
    VERSION.load(Ordering::Acquire)
}

/// # Safety
/// Both pointers must refer to terminated strings for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_compare_versions(
    a: *const c_char,
    b: *const c_char,
) -> c_int {
    if a.is_null() || b.is_null() {
        return 0;
    }
    // SAFETY: the C caller supplies the two version strings.
    unsafe { compare(CStr::from_ptr(a), CStr::from_ptr(b)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_compare_versions() {
        for (a, b, sign) in [
            ("0.2.1", "0.2.0", 1),
            ("0.2.0", "0.2.0", 0),
            ("0.1.9", "0.2.0", -1),
            ("0.10.0", "0.2.0", 1),
            ("1.0.0", "0.99.99", 1),
            ("0.0.1", "0.0.2", -1),
            ("v0.2.1", "0.2.1", 0),
            ("0.2.1", "v0.2.1", 0),
            ("0.2.1-dev", "0.2.1", -1),
            ("0.2.1", "0.2.1-dev", 1),
            ("0.2.1-dev", "0.2.1-dev", 0),
            ("0.3.0", "0.2.1-dev", 1),
            ("0.2.0", "0.2.1-dev", -1),
        ] {
            assert_eq!(compare_versions(a, b).signum(), sign);
        }
    }

    #[test]
    fn cli_version_get_set() {
        cli_set_version("1.2.3");
        assert_eq!(cli_get_version(), "1.2.3");
        cli_set_version("dev");
        assert_eq!(cli_get_version(), "dev");
    }
}
