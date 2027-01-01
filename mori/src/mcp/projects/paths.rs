//! Platform paths are byte strings. Only Windows compares UTF-16 code units.
use super::Owner;
use super::catalog;
#[cfg(not(windows))]
use super::contains;
use crate::compact::owned;
use crate::ffi_output::{c_str, written};
use crate::request::{optional, take};
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::{self, null_mut};
type Text = *const c_char;
type Output = *mut c_char;
type Handle = *mut c_void;

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_canonical_path(path: Text, out: Output, n: usize) -> i32;
    fn cbm_normalize_path_sep(path: Output) -> Output;
    fn cbm_validate_project_name(name: Text) -> bool;
    fn cbm_project_name_from_path(path: Text) -> Output;
    fn cbm_project_name_sanitize(path: Text) -> Output;
    fn cbm_opendir(path: Text) -> Handle;
    fn cbm_readdir(dir: Handle) -> Text;
    fn cbm_closedir(dir: Handle);
    fn cbm_file_exists(path: Text) -> bool;
    fn cbm_resolve_cache_dir() -> Text;
    fn cbm_log(level: i32, message: Text, ...);
    fn cbm_is_project_index_db(name: Text) -> bool;
    fn cbm_mcp_get_string_arg(params: Text, key: Text) -> Output;
}

#[cfg(windows)]
pub(super) fn contains(root: &CStr, candidate: &CStr) -> bool {
    unsafe extern "system" {
        fn CompareStringOrdinal(
            a: *const u16,
            n: i32,
            b: *const u16,
            m: i32,
            ignore_case: i32,
        ) -> i32;
    }
    let (Ok(root), Ok(candidate)) = (root.to_str(), candidate.to_str()) else {
        return false;
    };
    let a = root.encode_utf16().collect::<Vec<_>>();
    let b = candidate.encode_utf16().collect::<Vec<_>>();
    let n = a.len();
    if b.len() < n
        || !(matches!(a.last(), Some(47 | 92))
            || matches!(b.get(n), None | Some(47 | 92)))
    {
        return false;
    }
    // SAFETY: Both canonical paths hold at least n code units. Their maximum is 4095.
    unsafe {
        CompareStringOrdinal(a.as_ptr(), n as i32, b.as_ptr(), n as i32, 1) == 2
    }
}

pub(super) fn canonical(path: &CStr, normalize: bool) -> Option<CString> {
    let mut buf = [0; 4096];
    // SAFETY: The canonicalizer terminates the bounded buffer on success.
    unsafe {
        if cbm_canonical_path(c_str(path), buf.as_mut_ptr(), buf.len()) == 0 {
            return None;
        }
        if normalize || cfg!(windows) {
            cbm_normalize_path_sep(buf.as_mut_ptr());
        }
        Some(CStr::from_ptr(buf.as_ptr()).to_owned())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_path_within_root(root: Text, path: Text) -> bool {
    // SAFETY: The caller lends two terminated paths.
    let (Some(root), Some(path)) = (unsafe { (optional(root), optional(path)) })
    else {
        return false;
    };
    canonical(root, false)
        .zip(canonical(path, false))
        .is_some_and(|(root, path)| contains(&root, &path))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_repo_path_is_absolute(path: Text) -> bool {
    // SAFETY: The caller lends the normalized path.
    let Some(path) = (unsafe { optional(path) }) else {
        return false;
    };
    let path = path.to_bytes();
    #[cfg(windows)]
    return path.starts_with(b"//")
        || matches!(path,[drive,b':',b'/',..] if drive.is_ascii_alphabetic());
    #[cfg(not(windows))]
    path.starts_with(b"/")
}

fn canonical_repo(path: &CStr) -> Option<CString> {
    if path
        .to_bytes()
        .iter()
        .all(|b| matches!(b, b'/' | b'\\' | b':'))
    {
        None
    } else {
        canonical(path, true)
    }
}

unsafe fn replace(old: Output, new: Option<CString>) -> Output {
    let Some(new) = new else {
        return old;
    };
    let copy = owned(new.as_bytes());
    if copy.is_null() {
        return old;
    }
    // SAFETY: This helper consumes the caller's malloc-owned selection.
    unsafe {
        libc::free(old.cast());
    }
    copy
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_canonicalize_repo_path_if_exists(
    path: Output,
) -> Output {
    // SAFETY: The caller transfers a nullable malloc-owned path.
    unsafe { replace(path, optional(path).and_then(canonical_repo)) }
}

pub(crate) struct Directory(Handle);
impl Directory {
    pub(crate) fn open(path: &CStr) -> Option<Self> {
        // SAFETY: The directory handle does not retain the name.
        let handle = unsafe { cbm_opendir(c_str(path)) };
        if handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }
}
impl Iterator for Directory {
    type Item = CString;
    fn next(&mut self) -> Option<CString> {
        // SAFETY: The first field of cbm_dirent_t is its terminated name.
        // Copy it before another read can replace it.
        unsafe {
            loop {
                let name = cbm_readdir(self.0);
                if name.is_null() {
                    return None;
                }
                if cbm_is_project_index_db(name) {
                    return Some(CStr::from_ptr(name).to_owned());
                }
            }
        }
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        // SAFETY: This iterator owns its open handle.
        unsafe {
            cbm_closedir(self.0);
        }
    }
}

pub(crate) fn bounded(parts: &[&[u8]], cap: usize) -> CString {
    let mut bytes = parts.concat();
    bytes.truncate(cap.saturating_sub(1));
    CString::new(bytes).unwrap_or_default()
}

pub(crate) fn cache(cap: usize) -> CString {
    // SAFETY: Copy the thread-local cache path before another native call.
    unsafe {
        #[cfg(windows)]
        let fallback = || {
            optional(libc::getenv(c"TEMP".as_ptr()))
                .or_else(|| optional(libc::getenv(c"TMP".as_ptr())))
                .unwrap_or(c".")
        };
        #[cfg(not(windows))]
        let fallback = || c"/tmp";
        bounded(
            &[optional(cbm_resolve_cache_dir())
                .unwrap_or_else(fallback)
                .to_bytes()],
            cap,
        )
    }
}

fn valid(name: &CStr) -> bool {
    // SAFETY: Only a terminated name is inspected.
    unsafe { cbm_validate_project_name(c_str(name)) }
}

pub(crate) fn database(name: &CStr, cap: usize) -> CString {
    if !valid(name) {
        return CString::default();
    }
    bounded(
        &[cache(1024).as_bytes(), b"/", name.to_bytes(), b".db"],
        cap,
    )
}

unsafe fn copy(buf: Output, cap: usize, path: &CStr) -> Text {
    if cap != 0 {
        // SAFETY: Each caller bounds path to cap including its terminator.
        unsafe {
            ptr::copy_nonoverlapping(path.as_ptr(), buf, path.count_bytes() + 1);
            written(buf, path.count_bytes() + 1);
        }
    }
    buf
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_cache_dir(buf: Output, cap: usize) -> Text {
    // SAFETY: The caller supplies cap bytes.
    unsafe { copy(buf, cap, &cache(cap)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_project_db_path(
    name: Text,
    buf: Output,
    cap: usize,
) -> Text {
    // SAFETY: The caller lends the name and supplies cap bytes.
    unsafe {
        copy(
            buf,
            cap,
            &optional(name).map(|s| database(s, cap)).unwrap_or_default(),
        )
    }
}

fn exists(path: &CStr) -> bool {
    // SAFETY: The native check borrows one terminated path.
    unsafe { cbm_file_exists(c_str(path)) }
}

fn normalize(name: &CStr) -> Option<CString> {
    if !name.to_bytes().iter().any(|b| matches!(b, b'/' | b'\\')) {
        if name.to_bytes().is_ascii() {
            return None;
        }
        // SAFETY: The sanitizer returns a malloc-owned name.
        return unsafe { take(cbm_project_name_sanitize(c_str(name))) }
            .filter(|s| s.as_c_str() != c"root" && valid(s));
    }
    let repo = canonical_repo(name);
    let path = repo.as_deref().unwrap_or(name);
    // SAFETY: Derivation returns a malloc-owned name.
    let Some(derived) =
        (unsafe { take(cbm_project_name_from_path(c_str(path))) })
    else {
        return repo;
    };
    let db = database(&derived, 1024);
    if !db.is_empty() && exists(&db) {
        return Some(derived);
    }
    let mut owner = Owner::default();
    let dir = cache(1024);
    if let Some(real) = canonical(path, false)
        && let Some(entries) = Directory::open(&dir)
    {
        for file in entries {
            if let Ok(Some(record)) = catalog::identity(&dir, &file, 0) {
                let (name, root, _) = record.identity();
                if !root.is_empty()
                    && let Some(root) = canonical(root, false)
                {
                    owner.consider(&real, &root, name);
                }
            }
        }
        if let Some(name) = owner.name {
            resolved(c"mcp.project_path_resolved", c"path", &real, &name);
            return Some(name);
        }
    }
    Some(derived)
}

fn tail(name: &CStr) -> Option<CString> {
    if !valid(name) || exists(&database(name, 2048)) {
        return None;
    }
    let suffix = [b"-", name.to_bytes()].concat();
    let mut found = None;
    for file in Directory::open(&cache(1024))? {
        let Some(stem) = file.as_bytes().strip_suffix(b".db") else {
            continue;
        };
        if stem.len() > suffix.len()
            && stem.len() < 1024
            && stem.ends_with(&suffix)
        {
            if found.is_some() {
                return None;
            }
            found = CString::new(stem).ok();
        }
    }
    if let Some(name_match) = &found {
        resolved(c"mcp.project_tail_resolved", c"passed", name, name_match);
    }
    found
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_normalize_project_arg(name: Output) -> Output {
    // SAFETY: The caller transfers a nullable malloc-owned name.
    unsafe { replace(name, optional(name).and_then(normalize)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_resolve_project_tail(name: Output) -> Output {
    // SAFETY: The caller transfers a nullable malloc-owned name.
    unsafe { replace(name, optional(name).and_then(tail)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_get_project_arg(params: Text) -> Output {
    // SAFETY: The argument getter allocates each returned string with malloc.
    unsafe {
        for key in [c"project", c"project_name", c"project_id", c"projectName"] {
            let value = cbm_mcp_get_string_arg(params, c_str(key));
            if !value.is_null() {
                return cbm_mcp_resolve_project_tail(
                    cbm_mcp_normalize_project_arg(value),
                );
            }
        }
        null_mut()
    }
}

fn resolved(message: &CStr, key: &CStr, passed: &CStr, name: &CStr) {
    // SAFETY: Two pairs of terminated fields followed by a null sentinel.
    unsafe {
        cbm_log(
            1,
            c_str(message),
            c_str(key),
            c_str(passed),
            c"resolved".as_ptr(),
            c_str(name),
            ptr::null::<c_char>(),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_read_file_lines(
    path: Text,
    start: i32,
    end: i32,
) -> Output {
    unsafe extern "C" {
        fn cbm_fopen(path: Text, mode: Text) -> *mut libc::FILE;
    }
    let mut selected = Vec::new();
    let mut line = 1i64;
    let mut chunk = vec![0u8; 16384];
    // SAFETY: The caller lends the terminated path. This function owns the stream
    // through the last bounded read, including any short read before an error.
    unsafe {
        let stream = cbm_fopen(path, c"r".as_ptr());
        if stream.is_null() {
            return null_mut();
        }
        'read: loop {
            let n =
                libc::fread(chunk.as_mut_ptr().cast(), 1, chunk.len(), stream);
            if n == 0 {
                break;
            }
            for span in chunk[..n].split_inclusive(|&b| b == b'\n') {
                if (i64::from(start)..=i64::from(end)).contains(&line) {
                    selected.extend_from_slice(span);
                }
                if span.ends_with(b"\n") {
                    if line >= i64::from(end) {
                        break 'read;
                    }
                    line += 1;
                }
            }
        }
        libc::fclose(stream);
    }
    if matches!(selected.first(), None | Some(0)) {
        null_mut()
    } else {
        owned(&crate::source_text::source_text(&selected))
    }
}
