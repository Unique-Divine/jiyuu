use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_int, c_void};

const CAPACITY: usize = 512;
#[cfg(windows)]
const EXTENSIONS: &[&str] = &[".exe", ".cmd", ".bat", ".ps1"];
#[cfg(not(windows))]
const EXTENSIONS: &[&str] = &[];

unsafe extern "C" {
    fn cbm_env_dup(name: *const c_char) -> *mut c_char;
    fn cbm_free(class: c_int, value: *mut c_void);
    fn cbm_get_home_dir() -> *const c_char;
    #[cfg(windows)]
    fn cbm_app_config_dir() -> *const c_char;
    #[cfg(windows)]
    fn cbm_app_local_dir() -> *const c_char;
}

#[cfg(test)]
thread_local! {
    static TEST_ENV: std::cell::RefCell<Option<std::collections::HashMap<Vec<u8>, Vec<u8>>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn with_test_env<T>(
    entries: &[(&CStr, &str)],
    run: impl FnOnce() -> T,
) -> T {
    let entries: Vec<_> = entries
        .iter()
        .map(|(key, value)| (*key, value.as_bytes()))
        .collect();
    with_test_env_bytes(&entries, run)
}

#[cfg(test)]
pub(super) fn with_test_env_bytes<T>(
    entries: &[(&CStr, &[u8])],
    run: impl FnOnce() -> T,
) -> T {
    struct Reset(Option<std::collections::HashMap<Vec<u8>, Vec<u8>>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ENV.with_borrow_mut(|env| *env = self.0.take());
        }
    }
    let values = entries
        .iter()
        .map(|(key, value)| (key.to_bytes().to_vec(), value.to_vec()))
        .collect();
    let _reset = Reset(TEST_ENV.replace(Some(values)));
    run()
}

pub(super) fn env_bytes(name: &CStr) -> Option<Vec<u8>> {
    #[cfg(test)]
    if let Some(value) = TEST_ENV.with_borrow(|env| {
        env.as_ref()
            .map(|values| values.get(name.to_bytes()).cloned())
    }) {
        return value;
    }
    // SAFETY: the platform function borrows a terminated variable name.
    let value = unsafe { cbm_env_dup(name.as_ptr()) };
    if value.is_null() {
        return None;
    }
    // SAFETY: cbm_env_dup returns an owned terminated string.
    let result = unsafe { CStr::from_ptr(value) }.to_bytes().to_vec();
    // SAFETY: the duplicate belongs to CBM_MEM_CLASS_OTHER.
    unsafe { cbm_free(0, value.cast()) };
    Some(result)
}

#[cfg(windows)]
fn env(name: &CStr) -> Option<String> {
    String::from_utf8(env_bytes(name)?).ok()
}

fn borrowed_bytes(value: *const c_char) -> Option<Vec<u8>> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the platform getter returns a terminated thread-local string.
    Some(unsafe { CStr::from_ptr(value) }.to_bytes().to_vec())
}

#[cfg(windows)]
fn borrowed(value: *const c_char) -> Option<String> {
    String::from_utf8(borrowed_bytes(value)?).ok()
}

pub(super) fn app_config() -> Option<String> {
    #[cfg(windows)]
    {
        #[cfg(test)]
        if TEST_ENV.with_borrow(Option::is_some) {
            return env(c"APPDATA");
        }
        // SAFETY: the platform getter takes no arguments and returns TLS storage.
        borrowed(unsafe { cbm_app_config_dir() })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn app_local() -> Option<String> {
    #[cfg(test)]
    if TEST_ENV.with_borrow(Option::is_some) {
        return env(c"LOCALAPPDATA");
    }
    // SAFETY: the platform getter takes no arguments and returns TLS storage.
    borrowed(unsafe { cbm_app_local_dir() })
}

fn executable(path: &[u8]) -> bool {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        std::path::Path::new(std::ffi::OsStr::from_bytes(path))
    };
    #[cfg(windows)]
    let path = match std::str::from_utf8(path) {
        Ok(path) => std::path::Path::new(path),
        Err(_) => return false,
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o100 != 0
    }
    #[cfg(windows)]
    {
        let _ = meta;
        true
    }
}

fn truncate(path: &[u8]) -> &[u8] {
    &path[..path.len().min(CAPACITY - 1)]
}

fn probe(path: &[u8], extensions: &[&str]) -> Option<Vec<u8>> {
    let path = truncate(path);
    if executable(path) {
        return Some(path.to_vec());
    }
    extensions
        .iter()
        .map(|ext| truncate(&[path, ext.as_bytes()].concat()).to_vec())
        .find(|candidate| executable(candidate))
}

fn in_path(name: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let delim = if cfg!(windows) { b';' } else { b':' };
    path.split(|byte| *byte == delim)
        .filter(|dir| !dir.is_empty())
        .find_map(|dir| probe(&[dir, b"/", name].concat(), EXTENSIONS))
}

fn find_cli_bytes(name: &[u8], home_dir: &[u8]) -> Option<Vec<u8>> {
    if name.is_empty() {
        return None;
    }
    if let Some(found) = env_bytes(c"PATH").and_then(|path| in_path(name, &path))
    {
        return Some(found);
    }
    if home_dir.is_empty() {
        return None;
    }
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        paths.push([home_dir, b"/.local/bin/", name].concat());
        paths.push([home_dir, b"/.cargo/bin/", name].concat());
        if let Some(appdata) = app_config() {
            paths.push([appdata.as_bytes(), b"/npm/", name].concat());
        }
        if let Some(localapp) = app_local() {
            paths.push([localapp.as_bytes(), b"/mise/shims/", name].concat());
        }
        paths.push([home_dir, b"/scoop/shims/", name].concat());
    }
    #[cfg(not(windows))]
    {
        paths.push([b"/usr/local/bin/", name].concat());
        for suffix in ["/.npm/bin/", "/.local/bin/", "/.cargo/bin/"] {
            paths.push([home_dir, suffix.as_bytes(), name].concat());
        }
        #[cfg(target_os = "macos")]
        paths.push([b"/opt/homebrew/bin/", name].concat());
    }
    paths.iter().find_map(|path| probe(path, EXTENSIONS))
}

pub fn find_cli(name: &str, home_dir: &str) -> Option<String> {
    String::from_utf8(find_cli_bytes(name.as_bytes(), home_dir.as_bytes())?).ok()
}

fn agent_cli_exists_bytes(name: &[u8], home_dir: &[u8]) -> bool {
    // SAFETY: the platform home getter returns TLS storage or NULL.
    let actual = borrowed_bytes(unsafe { cbm_get_home_dir() });
    if actual.as_deref() == Some(home_dir) {
        return find_cli_bytes(name, home_dir).is_some();
    }
    if env_bytes(c"PATH")
        .and_then(|path| in_path(name, &path))
        .is_some()
    {
        return true;
    }
    !name.is_empty()
        && !home_dir.is_empty()
        && ["/.npm/bin/", "/.local/bin/", "/.cargo/bin/"]
            .iter()
            .any(|suffix| {
                let path = [home_dir, suffix.as_bytes(), name].concat();
                path.len() < CAPACITY && executable(&path)
            })
}

pub fn agent_cli_exists(name: &str, home_dir: &str) -> bool {
    agent_cli_exists_bytes(name.as_bytes(), home_dir.as_bytes())
}

/// # Safety
/// Each non-null input must address a terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_agent_cli_exists(
    name: *const c_char,
    home: *const c_char,
) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: C supplies a terminated name, and home may be NULL.
    let (name, home) = unsafe {
        (
            CStr::from_ptr(name).to_bytes(),
            if home.is_null() {
                &[]
            } else {
                CStr::from_ptr(home).to_bytes()
            },
        )
    };
    agent_cli_exists_bytes(name, home)
}

thread_local! {
    static RESULT: UnsafeCell<Box<[u8; CAPACITY]>> = UnsafeCell::new(Box::new([0; CAPACITY]));
}

/// # Safety
/// Each non-null input must address a terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_find_cli(
    name: *const c_char,
    home: *const c_char,
) -> *const c_char {
    if name.is_null() {
        return c"".as_ptr();
    }
    // SAFETY: C supplies a terminated name, and home may be NULL.
    let (name, home) = unsafe {
        (
            CStr::from_ptr(name).to_bytes(),
            if home.is_null() {
                &[]
            } else {
                CStr::from_ptr(home).to_bytes()
            },
        )
    };
    let Some(found) = find_cli_bytes(name, home) else {
        return c"".as_ptr();
    };
    RESULT.with(|storage| {
        // SAFETY: only this thread changes its own result, which remains allocated
        // until the thread exits and is overwritten by later successful calls.
        let buffer = unsafe { &mut **storage.get() };
        buffer[..found.len()].copy_from_slice(&found);
        buffer[found.len()] = 0;
        // SAFETY: the prefix and terminator are initialized by the Rust code.
        unsafe { crate::ffi_output::written(buffer.as_ptr(), found.len() + 1) };
        buffer.as_ptr().cast()
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn cli_find_cli_on_path() {
        let dir = std::env::temp_dir()
            .join(format!("mori-cli-path-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("fakecli");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let path = dir.as_os_str().as_bytes();
        assert!(in_path(b"nonexistent-binary-xyz", path).is_none());
        assert_eq!(
            in_path(b"fakecli", path).as_deref(),
            Some(file.as_os_str().as_bytes())
        );
        let mut long = vec![b'x'; 5000];
        long.push(b':');
        long.extend_from_slice(path);
        assert_eq!(
            in_path(b"fakecli", &long).as_deref(),
            Some(file.as_os_str().as_bytes())
        );
        // APFS refuses to create a name that is not UTF-8.
        if cfg!(not(target_os = "macos")) {
            let non_utf8 = dir.join(std::ffi::OsStr::from_bytes(b"fake\xff"));
            std::fs::rename(&file, &non_utf8).unwrap();
            assert_eq!(
                in_path(b"fake\xff", path).as_deref(),
                Some(non_utf8.as_os_str().as_bytes())
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, unix))]
#[path = "path_search_test.rs"]
mod fixture_tests;

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn cli_find_cli_windows_fallback_shims_issue221() {
        let fixture = std::env::temp_dir()
            .join(format!("mori-cli-windows-{}", std::process::id()));
        std::fs::create_dir(&fixture).unwrap();
        let home = fixture.to_str().unwrap().replace('\\', "/");
        with_test_env(
            &[
                (c"APPDATA", &home),
                (c"LOCALAPPDATA", &home),
                (c"USERPROFILE", &home),
                (c"PATH", "/nonexistent-repro221-path"),
            ],
            || {
                for subdir in [
                    ".local/bin",
                    ".cargo/bin",
                    "npm",
                    "mise/shims",
                    "scoop/shims",
                ] {
                    let dir = fixture.join(subdir);
                    std::fs::create_dir_all(&dir).unwrap();
                    let shim = dir.join("cbm-repro221-fb.cmd");
                    std::fs::write(
                        &shim,
                        "@echo off\r\nrem fake fallback shim\r\n",
                    )
                    .unwrap();
                    assert_eq!(
                        find_cli("cbm-repro221-fb", &home).unwrap(),
                        format!("{home}/{subdir}/cbm-repro221-fb.cmd")
                    );
                    std::fs::remove_file(shim).unwrap();
                }
            },
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }
}
