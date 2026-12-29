//! The path of the running binary.

/// `cbm_detect_self_path`: the path the OS reports for this process and
/// `true`, or the `~/.local/bin` fallback and `false`. The fallback is only
/// good as an install copy source, never as proof of ownership.
pub(super) fn detect(home: &std::path::Path) -> (std::path::PathBuf, bool) {
    // The standard library reads the same source per platform as the C:
    // /proc/self/exe, _NSGetExecutablePath, the BSD sysctl, or the wide
    // module path on Windows.
    let exact = std::env::current_exe().ok().filter(|path| {
        !path.as_os_str().is_empty() && path.as_os_str().len() < 1023
    });
    match exact {
        Some(path) if cfg!(windows) => {
            let path = path
                .into_os_string()
                .into_string()
                .ok()
                .map(super::engine::normalize_path_sep)
                .map(Into::into);
            (path.unwrap_or_default(), true)
        }
        Some(path) => (path, true),
        None if cfg!(windows) => {
            (home.join(".local/bin/codebase-memory-mcp.exe"), false)
        }
        None => (home.join(".local/bin/codebase-memory-mcp"), false),
    }
}
