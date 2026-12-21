//! Small helpers the engine shares with other modules, in the C return
//! conventions the engine was written against.
//!
//! `dir_exists` and `json_mcp_paths_equal` are private helpers of the clients
//! and client-config ports (`cli.c` 3037 and 2255). The copies here go away
//! when those modules export theirs.

use std::path::Path;

use crate::config_text_edit::{self as text, Markers, Ownership};

#[cfg(feature = "native-engine-abi")]
pub(in crate::install) fn os_string(
    value: &std::ffi::CStr,
) -> Option<std::ffi::OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(std::ffi::OsString::from_vec(value.to_bytes().to_vec()))
    }
    #[cfg(windows)]
    {
        value.to_str().ok().map(Into::into)
    }
}

/// `cbm_safe_getenv` into a buffer of `size` bytes: the settings resolver's
/// value, `None` when unset or longer than the buffer.
#[cfg(feature = "native-engine-abi")]
pub(in crate::install) fn env(
    name: &str,
    size: usize,
) -> Option<std::ffi::OsString> {
    use std::ffi::{CStr, CString, c_char};
    unsafe extern "C" {
        fn cbm_safe_getenv(
            name: *const c_char,
            buffer: *mut c_char,
            size: usize,
            fallback: *const c_char,
        ) -> *const c_char;
    }
    let name = CString::new(name).ok()?;
    let mut buffer = vec![0_u8; size.clamp(1, 8192)];
    // SAFETY: the name is NUL terminated and the buffer is writable for the
    // size passed with it. A non-null result points into that buffer.
    let value = unsafe {
        let value = cbm_safe_getenv(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            std::ptr::null(),
        );
        if value.is_null() {
            return None;
        }
        CStr::from_ptr(value)
    };
    os_string(value)
}

// Pure-Rust tests link no C and read every variable as unset, so they never
// see the settings of the machine they run on.
#[cfg(not(feature = "native-engine-abi"))]
pub(in crate::install) fn env(
    _name: &str,
    _size: usize,
) -> Option<std::ffi::OsString> {
    None
}

pub(in crate::install) fn env_text(name: &str, size: usize) -> Option<String> {
    env(name, size)?.into_string().ok()
}

/// `cbm_get_home_dir`: `HOME`, else `USERPROFILE`.
#[cfg(feature = "native-engine-abi")]
pub(in crate::install) fn home_path() -> Option<std::path::PathBuf> {
    unsafe extern "C" {
        fn cbm_get_home_dir() -> *const std::ffi::c_char;
    }
    // SAFETY: the getter takes no arguments and returns NULL or a
    // NUL-terminated string in thread-local storage.
    let home = unsafe {
        let home = cbm_get_home_dir();
        if home.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(home)
    };
    os_string(home).map(Into::into)
}

#[cfg(not(feature = "native-engine-abi"))]
pub(in crate::install) fn home_path() -> Option<std::path::PathBuf> {
    None
}

/// `cbm_resolve_cache_dir`: `CBM_CACHE_DIR`, else the default under home.
#[cfg(feature = "native-engine-abi")]
pub(in crate::install) fn cache_dir() -> Option<std::path::PathBuf> {
    unsafe extern "C" {
        fn cbm_resolve_cache_dir() -> *const std::ffi::c_char;
    }
    // SAFETY: the getter takes no arguments and returns NULL or a
    // NUL-terminated string in thread-local storage.
    let cache = unsafe {
        let cache = cbm_resolve_cache_dir();
        if cache.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(cache)
    };
    os_string(cache).map(Into::into)
}

#[cfg(not(feature = "native-engine-abi"))]
pub(in crate::install) fn cache_dir() -> Option<std::path::PathBuf> {
    None
}

/// `cbm_normalize_path_sep`: `\` becomes `/` and a drive letter is upper
/// case.
pub(in crate::install) fn normalize_path_sep(path: String) -> String {
    let mut path = path.replace('\\', "/").into_bytes();
    if let [drive, b':', rest @ ..] = path.as_mut_slice()
        && drive.is_ascii_lowercase()
        && rest.first().is_none_or(|byte| *byte == b'/')
    {
        drive.make_ascii_uppercase();
    }
    String::from_utf8(path).unwrap_or_default()
}

/// `cbm_normalize_path_sep` on a native path.
pub(in crate::install) fn normalize_path(
    path: std::path::PathBuf,
) -> std::path::PathBuf {
    let mut path = path.into_os_string().into_encoded_bytes();
    for byte in &mut path {
        if *byte == b'\\' {
            *byte = b'/';
        }
    }
    if let [drive, b':', rest @ ..] = path.as_mut_slice()
        && drive.is_ascii_lowercase()
        && rest.first().is_none_or(|byte| *byte == b'/')
    {
        drive.make_ascii_uppercase();
    }
    // SAFETY: only ASCII bytes were replaced, each by an ASCII byte, so the
    // bytes are still an encoded OS string.
    unsafe { std::ffi::OsString::from_encoded_bytes_unchecked(path) }.into()
}

/// `cbm_file_exists`: the path resolves, through symlinks, to anything.
pub(in crate::install) fn file_exists(
    path: &(impl AsRef<std::path::Path> + ?Sized),
) -> bool {
    std::fs::metadata(path).is_ok()
}

/// `dir_exists`: a directory, or a symlink the user owns to a directory the
/// user owns.
pub(in crate::install) fn dir_exists(
    path: &(impl AsRef<std::path::Path> + ?Sized),
) -> bool {
    let Ok(info) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if info.is_dir() {
        return true;
    }
    #[cfg(unix)]
    if info.file_type().is_symlink() {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        let user = unsafe { libc::geteuid() };
        return info.uid() == user
            && std::fs::metadata(path)
                .is_ok_and(|target| target.is_dir() && target.uid() == user);
    }
    false
}

/// `cbm_json_mcp_paths_equal`: equal after treating `\` as `/`, and ignoring
/// ASCII case on Windows.
pub(in crate::install) fn json_mcp_paths_equal(left: &str, right: &str) -> bool {
    json_mcp_paths_equal_bytes(left.as_bytes(), right.as_bytes())
}

pub(in crate::install) fn json_mcp_paths_equal_bytes(
    left: &[u8],
    right: &[u8],
) -> bool {
    let fold = |byte: u8| {
        let byte = if byte == b'\\' { b'/' } else { byte };
        if cfg!(windows) {
            byte.to_ascii_lowercase()
        } else {
            byte
        }
    };
    left.len() == right.len()
        && left
            .iter()
            .copied()
            .zip(right.iter().copied())
            .all(|(a, b)| fold(a) == fold(b))
}

/// `cbm_same_file`: both paths name the same file on disk.
pub(in crate::install) fn same_file(left: &str, right: &str) -> bool {
    same_file_path(Path::new(left), Path::new(right))
}

pub(in crate::install) fn same_file_path(left: &Path, right: &Path) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::metadata(left), std::fs::metadata(right))
    else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        // File indexes are unreliable on Windows; compare the paths.
        let _ = (a, b);
        let normal = |path: &str| cut_c(path).replace('\\', "/");
        left.to_str()
            .zip(right.to_str())
            .is_some_and(|(left, right)| normal(left) == normal(right))
    }
}

#[cfg(windows)]
fn cut_c(path: &str) -> &str {
    let mut end = path.len().min(1023);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    &path[..end]
}

fn status(result: std::io::Result<Ownership>) -> i32 {
    match result {
        Ok(Ownership::Owned) => 0,
        Ok(Ownership::Foreign) => 1,
        Err(_) => -1,
    }
}

fn edit(result: std::io::Result<()>) -> i32 {
    status(result.map(|()| Ownership::Owned))
}

fn released_bytes<'a>(released: &[&'a str]) -> Vec<&'a [u8]> {
    released.iter().map(|text| text.as_bytes()).collect()
}

/// `cbm_text_owned_document_status`: 0 ours or absent, 1 foreign, -1 error.
pub(in crate::install) fn text_owned_document_status(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    current: &str,
    released: &[&str],
) -> i32 {
    text_owned_document_status_path(path.as_ref(), current, released)
}

pub(in crate::install) fn text_owned_document_status_path(
    path: &Path,
    current: &str,
    released: &[&str],
) -> i32 {
    status(text::document_status(
        path,
        current.as_bytes(),
        &released_bytes(released),
    ))
}

/// `cbm_text_migrate_owned_document`: write `current` over a document that
/// is absent, current, or a released version. 1 leaves a foreign file alone.
pub(in crate::install) fn text_migrate_owned_document(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    current: &str,
    released: &[&str],
) -> i32 {
    text_migrate_owned_document_path(path.as_ref(), current, released)
}

pub(in crate::install) fn text_migrate_owned_document_path(
    path: &Path,
    current: &str,
    released: &[&str],
) -> i32 {
    status(text::migrate(
        path,
        current.as_bytes(),
        &released_bytes(released),
        None,
    ))
}

/// `cbm_text_remove_owned_document_any`.
pub(in crate::install) fn text_remove_owned_document_any(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    current: &str,
    released: &[&str],
) -> i32 {
    text_remove_owned_document_any_path(path.as_ref(), current, released)
}

pub(in crate::install) fn text_remove_owned_document_any_path(
    path: &Path,
    current: &str,
    released: &[&str],
) -> i32 {
    status(text::remove_document(
        path,
        current.as_bytes(),
        &released_bytes(released),
    ))
}

/// `cbm_text_remove_owned_document`.
pub(in crate::install) fn text_remove_owned_document(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    owned: &str,
) -> i32 {
    text_remove_owned_document_any(path, owned, &[])
}

/// `cbm_text_managed_block_status`: 0 when the file is absent, blank, or
/// carries our markers; 1 when it holds only someone else's content.
pub(in crate::install) fn text_managed_block_status(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    begin: &str,
    end: &str,
) -> i32 {
    status(
        Markers::new(begin.as_bytes(), end.as_bytes())
            .and_then(|markers| text::block_status(path.as_ref(), markers)),
    )
}

/// `cbm_text_upsert_managed_block`.
pub(in crate::install) fn text_upsert_managed_block(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    begin: &str,
    end: &str,
    content: &str,
) -> i32 {
    edit(
        Markers::new(begin.as_bytes(), end.as_bytes()).and_then(|markers| {
            text::upsert(
                path.as_ref(),
                markers,
                content.as_bytes(),
                16 * 1024 * 1024,
            )
        }),
    )
}

/// `cbm_text_remove_managed_block`.
pub(in crate::install) fn text_remove_managed_block(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    begin: &str,
    end: &str,
) -> i32 {
    edit(
        Markers::new(begin.as_bytes(), end.as_bytes())
            .and_then(|markers| text::remove_block(path.as_ref(), markers)),
    )
}

fn c_text(values: [&str; 3]) -> Option<[std::ffi::CString; 3]> {
    let [a, b, c] = values.map(std::ffi::CString::new);
    Some([a.ok()?, b.ok()?, c.ok()?])
}

/// `cbm_json_like_add_unique_string`: 0 when the array holds `value` after.
pub(in crate::install) fn json_like_add_unique_string(
    file: &(impl AsRef<std::path::Path> + ?Sized),
    key: &str,
    value: &(impl AsRef<std::path::Path> + ?Sized),
) -> i32 {
    // The C editor refuses a string that is not UTF-8, on add and remove.
    let Some(value) = value.as_ref().to_str() else {
        return -1;
    };
    let Ok(file) =
        std::ffi::CString::new(file.as_ref().as_os_str().as_encoded_bytes())
    else {
        return -1;
    };
    match crate::config_json_like::add_unique_string_at_path(
        &file,
        &[],
        key,
        value,
    ) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// `cbm_json_like_remove_string`.
pub(in crate::install) fn json_like_remove_string(
    file: &(impl AsRef<std::path::Path> + ?Sized),
    key: &str,
    value: &(impl AsRef<std::path::Path> + ?Sized),
) -> i32 {
    // The C editor refuses a string that is not UTF-8, on add and remove.
    let Some(value) = value.as_ref().to_str() else {
        return -1;
    };
    let Ok(file) =
        std::ffi::CString::new(file.as_ref().as_os_str().as_encoded_bytes())
    else {
        return -1;
    };
    match crate::config_json_like::remove_string_at_path(&file, &[], key, value)
    {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

fn yaml_string_list_item(
    path: &Path,
    key: &str,
    item: &str,
    remove: bool,
) -> i32 {
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
    else {
        return -1;
    };
    // The C callers passed C strings, which cannot hold a NUL.
    if key.contains('\0') || item.contains('\0') {
        return -1;
    }
    crate::config_yaml_edit::string_list_item(&path, key, item, remove)
        .unwrap_or(-1)
}

/// Add `item` to the top-level string list `key`: 0 done, -1 refused.
pub(in crate::install) fn yaml_upsert_string_list_item(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    key: &str,
    item: &(impl AsRef<std::path::Path> + ?Sized),
) -> i32 {
    // The C editor refuses an item that is not UTF-8, on add and remove.
    let Some(item) = item.as_ref().to_str() else {
        return -1;
    };
    yaml_string_list_item(path.as_ref(), key, item, false)
}

/// Remove `item` from the top-level string list `key`.
pub(in crate::install) fn yaml_remove_string_list_item(
    path: &(impl AsRef<std::path::Path> + ?Sized),
    key: &str,
    item: &(impl AsRef<std::path::Path> + ?Sized),
) -> i32 {
    // The C editor refuses an item that is not UTF-8, on add and remove.
    let Some(item) = item.as_ref().to_str() else {
        return -1;
    };
    yaml_string_list_item(path.as_ref(), key, item, true)
}
