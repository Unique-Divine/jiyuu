//! Remove matching user PATH segments while retaining their neighbors verbatim.

fn trim_end(value: &[u16], segment: bool) -> &[u16] {
    let mut end = value.len();
    while end > 0 {
        let last = value[end - 1];
        if last == u16::from(b'/')
            || last == u16::from(b'\\')
            || (segment && (last == u16::from(b' ') || last == u16::from(b'\t')))
        {
            end -= 1;
        } else {
            break;
        }
    }
    &value[..end]
}

pub(super) fn remove_segments(
    existing: &[u16],
    directory: &[u16],
    equal: impl Fn(&[u16], &[u16]) -> bool,
) -> Option<Vec<u16>> {
    let directory = trim_end(directory, false);
    let mut rebuilt = Vec::with_capacity(existing.len());
    let mut removed = false;
    let mut wrote_segment = false;
    let mut rest = existing;
    while !rest.is_empty() {
        let end = rest.iter().position(|&c| c == u16::from(b';'));
        let segment = &rest[..end.unwrap_or(rest.len())];
        let start = segment
            .iter()
            .position(|&c| c != u16::from(b' ') && c != u16::from(b'\t'))
            .unwrap_or(segment.len());
        let trimmed = trim_end(&segment[start..], true);
        if trimmed.len() == directory.len() && equal(trimmed, directory) {
            removed = true;
        } else {
            if wrote_segment {
                rebuilt.push(u16::from(b';'));
            }
            rebuilt.extend(segment);
            wrote_segment = true;
        }
        rest = end.map_or(&[], |index| &rest[index + 1..]);
    }
    removed.then_some(rebuilt)
}

/// What removing a directory from the current-user PATH did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Removal {
    Removed,
    Absent,
    Failed,
}

// A test build compiles only the stand-in below, so no test can open the
// PATH of the account that runs it.
#[cfg(all(windows, not(test)))]
mod registry {
    use std::ffi::{c_int, c_void};
    use std::ptr::null_mut;

    use super::{Removal, remove_segments};

    type Key = *mut c_void;

    const HKEY_CURRENT_USER: Key = 0x8000_0001_u32 as i32 as isize as Key;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const KEY_SET_VALUE: u32 = 0x0002;
    const KEY_WOW64_64KEY: u32 = 0x0100;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_ENVVAR_NOT_FOUND: u32 = 203;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const RUN_ID_LENGTH: usize = 32;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            key: Key,
            subkey: *const u16,
            options: u32,
            access: u32,
            result: *mut Key,
        ) -> i32;
        fn RegQueryValueExW(
            key: Key,
            name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            bytes: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            key: Key,
            name: *const u16,
            reserved: u32,
            kind: u32,
            data: *const u8,
            bytes: u32,
        ) -> i32;
        fn RegCloseKey(key: Key) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetEnvironmentVariableW(
            name: *const u16,
            buffer: *mut u16,
            size: u32,
        ) -> u32;
        fn SetLastError(code: u32);
        fn GetLastError() -> u32;
    }

    unsafe extern "C" {
        fn _wcsnicmp(left: *const u16, right: *const u16, count: usize)
        -> c_int;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn smoke_download_url_valid() -> bool {
        let mut url = [0_u16; 128];
        // SAFETY: the name is NUL terminated and the buffer holds 128 units.
        let length = unsafe {
            GetEnvironmentVariableW(
                wide("SMOKE_DOWNLOAD_URL").as_ptr(),
                url.as_mut_ptr(),
                url.len() as u32,
            )
        } as usize;
        if length == 0 || length >= url.len() {
            return false;
        }
        let prefix: Vec<u16> = "http://127.0.0.1:".encode_utf16().collect();
        let Some(digits) = url[..length].strip_prefix(prefix.as_slice()) else {
            return false;
        };
        if digits.is_empty() {
            return false;
        }
        let mut port = 0_u32;
        for &unit in digits {
            if !(u16::from(b'0')..=u16::from(b'9')).contains(&unit) {
                return false;
            }
            let digit = u32::from(unit - u16::from(b'0'));
            if port > (65535 - digit) / 10 {
                return false;
            }
            port = port * 10 + digit;
        }
        port > 0
    }

    // The release smoke test runs the real query and write path against a
    // GUID-named scratch key. That key is accepted only when the whole local
    // loopback smoke contract holds; any invalid gate fails closed.
    fn open_user_path_key() -> Option<Key> {
        let name = wide("CBM_TEST_WINDOWS_USER_PATH_RUN_ID");
        let mut environment: Key = null_mut();
        // SAFETY: the names are NUL terminated and every out pointer and
        // buffer is valid for the size passed with it.
        unsafe {
            SetLastError(0);
            let needed = GetEnvironmentVariableW(name.as_ptr(), null_mut(), 0);
            if needed == 0 && GetLastError() == ERROR_ENVVAR_NOT_FOUND {
                let opened = RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    wide("Environment").as_ptr(),
                    0,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    &mut environment,
                );
                return (opened == ERROR_SUCCESS).then_some(environment);
            }
            let mut run_id = [0_u16; RUN_ID_LENGTH + 1];
            if needed as usize != RUN_ID_LENGTH + 1
                || GetEnvironmentVariableW(
                    name.as_ptr(),
                    run_id.as_mut_ptr(),
                    run_id.len() as u32,
                ) as usize
                    != RUN_ID_LENGTH
            {
                return None;
            }
            let hex = |unit: &u16| {
                u8::try_from(*unit).is_ok_and(|byte| byte.is_ascii_hexdigit())
            };
            if !run_id[..RUN_ID_LENGTH].iter().all(hex) {
                return None;
            }
            SetLastError(0);
            let smoke_root = GetEnvironmentVariableW(
                wide("SMOKE_TEMP_ROOT").as_ptr(),
                null_mut(),
                0,
            );
            if smoke_root <= 1 || !smoke_download_url_valid() {
                return None;
            }
            let key_path = wide(&format!(
                "Software\\CodebaseMemoryMCP\\Smoke\\{}",
                String::from_utf16_lossy(&run_id[..RUN_ID_LENGTH])
            ));
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_path.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY,
                &mut environment,
            ) != ERROR_SUCCESS
            {
                return None;
            }
            let mut sentinel = [0_u16; RUN_ID_LENGTH + 1];
            let mut kind = 0_u32;
            let mut bytes = std::mem::size_of_val(&sentinel) as u32;
            let status = RegQueryValueExW(
                environment,
                wide("CbmSmokeRunId").as_ptr(),
                null_mut(),
                &mut kind,
                sentinel.as_mut_ptr().cast(),
                &mut bytes,
            );
            if status != ERROR_SUCCESS
                || kind != REG_SZ
                || bytes as usize != std::mem::size_of_val(&sentinel)
                || sentinel != run_id
            {
                RegCloseKey(environment);
                return None;
            }
        }
        Some(environment)
    }

    fn equal(left: &[u16], right: &[u16]) -> bool {
        // SAFETY: remove_segments passes two slices of the same length.
        unsafe { _wcsnicmp(left.as_ptr(), right.as_ptr(), left.len()) == 0 }
    }

    /// Remove `bin_dir` from the persistent current-user PATH and keep every
    /// other segment as written. A dry run reports without writing.
    pub(in crate::install) fn remove_user_path(
        bin_dir: &[u8],
        dry_run: bool,
    ) -> Removal {
        let Some(directory) = std::str::from_utf8(bin_dir)
            .ok()
            .filter(|text| !text.is_empty())
        else {
            return Removal::Failed;
        };
        let directory: Vec<u16> = directory.encode_utf16().collect();
        let Some(environment) = open_user_path_key() else {
            return Removal::Failed;
        };
        let path = wide("Path");
        let mut kind = REG_EXPAND_SZ;
        let mut bytes = 0_u32;
        // SAFETY: the key is open, the value name is NUL terminated, and the
        // data buffer is as large as the byte count passed with it.
        let result = unsafe {
            let queried = RegQueryValueExW(
                environment,
                path.as_ptr(),
                null_mut(),
                &mut kind,
                null_mut(),
                &mut bytes,
            );
            if queried == ERROR_FILE_NOT_FOUND {
                Removal::Absent
            } else if queried != ERROR_SUCCESS
                || (kind != REG_SZ && kind != REG_EXPAND_SZ)
            {
                Removal::Failed
            } else {
                let mut existing = vec![0_u16; bytes as usize / 2 + 1];
                let mut read_bytes = bytes;
                if RegQueryValueExW(
                    environment,
                    path.as_ptr(),
                    null_mut(),
                    &mut kind,
                    existing.as_mut_ptr().cast(),
                    &mut read_bytes,
                ) != ERROR_SUCCESS
                {
                    Removal::Failed
                } else {
                    let length = existing
                        .iter()
                        .position(|&unit| unit == 0)
                        .unwrap_or(existing.len() - 1);
                    match remove_segments(&existing[..length], &directory, equal)
                    {
                        None => Removal::Absent,
                        Some(_) if dry_run => Removal::Removed,
                        Some(mut rebuilt) => {
                            rebuilt.push(0);
                            let stored = RegSetValueExW(
                                environment,
                                path.as_ptr(),
                                0,
                                kind,
                                rebuilt.as_ptr().cast(),
                                (rebuilt.len() * 2) as u32,
                            );
                            if stored == ERROR_SUCCESS {
                                Removal::Removed
                            } else {
                                Removal::Failed
                            }
                        }
                    }
                }
            }
        };
        // SAFETY: the key was opened above and is closed exactly once.
        unsafe { RegCloseKey(environment) };
        result
    }
}

#[cfg(all(windows, not(test)))]
pub(super) use registry::remove_user_path;

/// The test stand-in: it reports the directory as not on the PATH, which is
/// what the C did to the registry under its activation test seam.
#[cfg(all(windows, test))]
pub(super) fn remove_user_path(_bin_dir: &[u8], _dry_run: bool) -> Removal {
    Removal::Absent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remove(value: &str, directory: &str) -> Option<String> {
        let existing: Vec<u16> = value.encode_utf16().collect();
        let directory: Vec<u16> = directory.encode_utf16().collect();
        let rebuilt = remove_segments(&existing, &directory, |left, right| {
            String::from_utf16_lossy(left).to_lowercase()
                == String::from_utf16_lossy(right).to_lowercase()
        })?;
        Some(String::from_utf16(&rebuilt).unwrap())
    }

    #[test]
    fn cli_uninstall_removes_only_its_own_windows_user_path_entry_issue2117() {
        let directory = r"C:\Users\dev\install_Ωμέγα\bin";
        let other = r"C:\Tools\alpha;C:\Tools\omega";
        assert_eq!(
            remove(&format!("{other};{directory}"), directory).as_deref(),
            Some(other)
        );
        assert_eq!(remove(other, directory), None);
        let middle = format!(r"C:\Tools\alpha;{directory};C:\Tools\omega");
        assert_eq!(remove(&middle, directory).as_deref(), Some(other));
    }

    #[test]
    fn retains_spaces_and_empty_segments_in_unrelated_entries() {
        assert_eq!(
            remove(" a ;; C:\\BIN\\ ;b ", "c:\\bin").as_deref(),
            Some(" a ;;b ")
        );
    }
}
