//! Project test globs for detect_changes' product seed filter.
use super::native::{File, Metadata, metadata};
use crate::request::Arguments;
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

unsafe extern "C" {
    fn cbm_gitignore_parse(text: *const c_char) -> *mut c_void;
    fn cbm_gitignore_matches(
        matcher: *const c_void,
        path: *const c_char,
        dir: bool,
    ) -> bool;
    fn cbm_gitignore_free(matcher: *mut c_void);
}

struct Config {
    digest: CString,
    matcher: *mut c_void,
}

impl Drop for Config {
    fn drop(&mut self) {
        // SAFETY: The config owns the matcher and free accepts null.
        unsafe { cbm_gitignore_free(self.matcher) };
    }
}

fn patterns(bytes: &[u8]) -> Option<CString> {
    let mut object = CString::new(bytes).ok()?;
    for key in ["test_impact", "tests", "test_globs"] {
        let args = Arguments::parse(&object).ok()?;
        if key == "tests"
            && (args.keys().filter(|k| *k == "version").count() != 1
                || args.get("version")?.get() != "1")
        {
            return None;
        }
        match args.keys().filter(|k| *k == key).count() {
            0 => return Some(CString::default()),
            1 => object = CString::new(args.get(key)?.get()).ok()?,
            _ => return None,
        }
    }
    let globs: Vec<String> = serde_json::from_slice(object.to_bytes()).ok()?;
    let mut text = String::new();
    for glob in globs {
        if glob.is_empty()
            || glob.starts_with(['!', '#'])
            || glob.contains(['\r', '\n'])
            || glob.ends_with([' ', '\t'])
        {
            return None;
        }
        text.push_str(&glob);
        text.push('\n');
    }
    CString::new(text).ok()
}

fn load(path: &CStr, optional: bool) -> Option<Config> {
    const MAX: usize = 65536;
    if path.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    let mut matcher = ptr::null_mut();
    match metadata(path) {
        Metadata::Absent if optional => {
            hash.update(b"cbm-test-config-absent-v1\0")
        }
        Metadata::Known(info) if info.is_regular && info.size <= MAX as i64 => {
            let mut file = File::open(path)?;
            let mut bytes = vec![0; MAX + 1];
            let n = file.read(&mut bytes);
            if file.failed() || !file.close() || n > MAX {
                return None;
            }
            bytes.truncate(n);
            hash.update(b"cbm-test-config-bytes-v1\0");
            hash.update(&bytes);
            let globs = patterns(&bytes)?;
            if !globs.is_empty() {
                // SAFETY: The parser copies the terminated pattern list.
                matcher = unsafe { cbm_gitignore_parse(globs.as_ptr()) };
                if matcher.is_null() {
                    return None;
                }
            }
        }
        _ => return None,
    }
    Some(Config {
        matcher,
        digest: CString::new(format!("{:x}", hash.finalize())).ok()?,
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_test_config_load(
    path: *const c_char,
    optional: bool,
) -> *mut Config {
    if path.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller supplies a terminated path.
    load(unsafe { CStr::from_ptr(path) }, optional)
        .map_or(ptr::null_mut(), |config| Box::into_raw(Box::new(config)))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_test_config_free(config: *mut Config) {
    if !config.is_null() {
        // SAFETY: Caller returns the unique allocation from load.
        drop(unsafe { Box::from_raw(config) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_test_config_digest(
    config: *const Config,
) -> *const c_char {
    // SAFETY: Caller holds the config while borrowing its digest.
    unsafe { config.as_ref() }.map_or(c"".as_ptr(), |c| c.digest.as_ptr())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_test_config_is_test_file(
    config: *const Config,
    file: *const c_char,
) -> bool {
    // SAFETY: Caller lends a live config and terminated path, or null.
    unsafe {
        let Some(config) = config.as_ref() else {
            return false;
        };
        if config.matcher.is_null() || file.is_null() {
            return false;
        }
        if cbm_gitignore_matches(config.matcher, file, false) {
            return true;
        }
        let path = CStr::from_ptr(file).to_bytes();
        for (i, &b) in path.iter().enumerate() {
            if b == b'/'
                && let Ok(dir) = CString::new(&path[..i])
                && cbm_gitignore_matches(config.matcher, dir.as_ptr(), true)
            {
                return true;
            }
        }
        false
    }
}
