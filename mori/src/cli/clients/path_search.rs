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

pub(super) fn env(name: &CStr) -> Option<String> {
    // SAFETY: the platform function borrows a terminated variable name.
    let value = unsafe { cbm_env_dup(name.as_ptr()) };
    if value.is_null() {
        return None;
    }
    // SAFETY: cbm_env_dup returns an owned terminated string.
    let result = unsafe { CStr::from_ptr(value) }
        .to_str()
        .ok()
        .map(str::to_owned);
    // SAFETY: the duplicate belongs to CBM_MEM_CLASS_OTHER.
    unsafe { cbm_free(0, value.cast()) };
    result
}

fn borrowed(value: *const c_char) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the platform getter returns a terminated thread-local string.
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

pub(super) fn app_config() -> Option<String> {
    #[cfg(windows)]
    {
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
    // SAFETY: the platform getter takes no arguments and returns TLS storage.
    borrowed(unsafe { cbm_app_local_dir() })
}

fn executable(path: &str) -> bool {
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

fn truncate(path: &str) -> String {
    let mut end = path.len().min(CAPACITY - 1);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    path[..end].to_owned()
}

fn probe(path: &str, extensions: &[&str]) -> Option<String> {
    let path = truncate(path);
    if executable(&path) {
        return Some(path);
    }
    extensions
        .iter()
        .map(|ext| truncate(&format!("{path}{ext}")))
        .find(|candidate| executable(candidate))
}

fn in_path(name: &str, path: &str) -> Option<String> {
    let delim = if cfg!(windows) { ';' } else { ':' };
    path.split(delim)
        .filter(|dir| !dir.is_empty())
        .find_map(|dir| probe(&format!("{dir}/{name}"), EXTENSIONS))
}

pub fn find_cli(name: &str, home_dir: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    if let Some(found) = env(c"PATH").and_then(|path| in_path(name, &path)) {
        return Some(found);
    }
    if home_dir.is_empty() {
        return None;
    }
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        paths.push(format!("{home_dir}/.local/bin/{name}"));
        paths.push(format!("{home_dir}/.cargo/bin/{name}"));
        if let Some(appdata) = app_config() {
            paths.push(format!("{appdata}/npm/{name}"));
        }
        if let Some(localapp) = app_local() {
            paths.push(format!("{localapp}/mise/shims/{name}"));
        }
        paths.push(format!("{home_dir}/scoop/shims/{name}"));
    }
    #[cfg(not(windows))]
    {
        paths.push(format!("/usr/local/bin/{name}"));
        for suffix in [".npm/bin", ".local/bin", ".cargo/bin"] {
            paths.push(format!("{home_dir}/{suffix}/{name}"));
        }
        #[cfg(target_os = "macos")]
        paths.push(format!("/opt/homebrew/bin/{name}"));
    }
    paths.iter().find_map(|path| probe(path, EXTENSIONS))
}

pub fn agent_cli_exists(name: &str, home_dir: &str) -> bool {
    // SAFETY: the platform home getter returns TLS storage or NULL.
    let actual = borrowed(unsafe { cbm_get_home_dir() });
    if actual.as_deref() == Some(home_dir) {
        return find_cli(name, home_dir).is_some();
    }
    if env(c"PATH").and_then(|path| in_path(name, &path)).is_some() {
        return true;
    }
    !name.is_empty()
        && !home_dir.is_empty()
        && [".npm/bin", ".local/bin", ".cargo/bin"]
            .iter()
            .any(|suffix| {
                let path = format!("{home_dir}/{suffix}/{name}");
                path.len() < CAPACITY && executable(&path)
            })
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
            CStr::from_ptr(name).to_str(),
            if home.is_null() {
                Ok("")
            } else {
                CStr::from_ptr(home).to_str()
            },
        )
    };
    let (Ok(name), Ok(home)) = (name, home) else {
        return c"".as_ptr();
    };
    let Some(found) = find_cli(name, home) else {
        return c"".as_ptr();
    };
    RESULT.with(|storage| {
        // SAFETY: only this thread changes its own result, which remains allocated
        // until the thread exits and is overwritten only by the next successful call.
        let buffer = unsafe { &mut **storage.get() };
        buffer[..found.len()].copy_from_slice(found.as_bytes());
        buffer[found.len()] = 0;
        buffer.as_ptr().cast()
    })
}
