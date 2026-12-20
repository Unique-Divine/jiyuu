//! Small helpers the engine shares with other modules, in the C return
//! conventions the engine was written against.
//!
//! `dir_exists` and `json_mcp_paths_equal` are private helpers of the clients
//! and client-config ports (`cli.c` 3037 and 2255). The copies here go away
//! when those modules export theirs.

use std::path::Path;

use crate::config_text_edit::{self as text, Markers, Ownership};

/// `cbm_safe_getenv` into a buffer of `size` bytes: the settings resolver's
/// value, `None` when unset or longer than the buffer.
#[cfg(feature = "native-engine-abi")]
pub(in crate::install) fn env(name: &str, size: usize) -> Option<String> {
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
    value.to_str().ok().map(str::to_owned)
}

// shortcut: pure-Rust tests link no C, so they read the process environment
// and skip the settings resolver.
#[cfg(not(feature = "native-engine-abi"))]
pub(in crate::install) fn env(name: &str, size: usize) -> Option<String> {
    std::env::var(name).ok().filter(|value| value.len() < size)
}

/// `cbm_get_home_dir`: `HOME`, else `USERPROFILE`.
#[cfg(feature = "native-engine-abi")]
pub(in crate::install) fn home_dir() -> Option<String> {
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
    home.to_str().ok().map(str::to_owned)
}

#[cfg(not(feature = "native-engine-abi"))]
pub(in crate::install) fn home_dir() -> Option<String> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .find_map(|name| env(name, 256).filter(|value| !value.is_empty()))
}

/// `cbm_file_exists`: the path resolves, through symlinks, to anything.
pub(in crate::install) fn file_exists(path: &str) -> bool {
    std::fs::metadata(path).is_ok()
}

/// `dir_exists`: a directory, or a symlink the user owns to a directory the
/// user owns.
pub(in crate::install) fn dir_exists(path: &str) -> bool {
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
            .bytes()
            .zip(right.bytes())
            .all(|(a, b)| fold(a) == fold(b))
}

/// `cbm_same_file`: both paths name the same file on disk.
pub(in crate::install) fn same_file(left: &str, right: &str) -> bool {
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
        normal(left) == normal(right)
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
    path: &str,
    current: &str,
    released: &[&str],
) -> i32 {
    status(text::document_status(
        Path::new(path),
        current.as_bytes(),
        &released_bytes(released),
    ))
}

/// `cbm_text_migrate_owned_document`: write `current` over a document that
/// is absent, current, or a released version. 1 leaves a foreign file alone.
pub(in crate::install) fn text_migrate_owned_document(
    path: &str,
    current: &str,
    released: &[&str],
) -> i32 {
    status(text::migrate(
        Path::new(path),
        current.as_bytes(),
        &released_bytes(released),
        None,
    ))
}

/// `cbm_text_remove_owned_document_any`.
pub(in crate::install) fn text_remove_owned_document_any(
    path: &str,
    current: &str,
    released: &[&str],
) -> i32 {
    status(text::remove_document(
        Path::new(path),
        current.as_bytes(),
        &released_bytes(released),
    ))
}

/// `cbm_text_remove_owned_document`.
pub(in crate::install) fn text_remove_owned_document(
    path: &str,
    owned: &str,
) -> i32 {
    text_remove_owned_document_any(path, owned, &[])
}

/// `cbm_text_managed_block_status`: 0 when the file is absent, blank, or
/// carries our markers; 1 when it holds only someone else's content.
pub(in crate::install) fn text_managed_block_status(
    path: &str,
    begin: &str,
    end: &str,
) -> i32 {
    status(
        Markers::new(begin.as_bytes(), end.as_bytes())
            .and_then(|markers| text::block_status(Path::new(path), markers)),
    )
}

/// `cbm_text_upsert_managed_block`.
pub(in crate::install) fn text_upsert_managed_block(
    path: &str,
    begin: &str,
    end: &str,
    content: &str,
) -> i32 {
    edit(
        Markers::new(begin.as_bytes(), end.as_bytes()).and_then(|markers| {
            text::upsert(
                Path::new(path),
                markers,
                content.as_bytes(),
                16 * 1024 * 1024,
            )
        }),
    )
}

/// `cbm_text_remove_managed_block`.
pub(in crate::install) fn text_remove_managed_block(
    path: &str,
    begin: &str,
    end: &str,
) -> i32 {
    edit(
        Markers::new(begin.as_bytes(), end.as_bytes())
            .and_then(|markers| text::remove_block(Path::new(path), markers)),
    )
}
