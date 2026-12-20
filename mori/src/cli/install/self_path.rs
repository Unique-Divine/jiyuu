//! The path of the running binary.

/// `cbm_detect_self_path`: the path the OS reports for this process and
/// `true`, or the `~/.local/bin` fallback and `false`. The fallback is only
/// good as an install copy source, never as proof of ownership.
pub(super) fn detect(home: &str) -> (String, bool) {
    // The standard library reads the same source per platform as the C:
    // /proc/self/exe, _NSGetExecutablePath, the BSD sysctl, or the wide
    // module path on Windows.
    let exact = std::env::current_exe()
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .filter(|path| !path.is_empty() && path.len() < 1023);
    match exact {
        Some(path) if cfg!(windows) => {
            (super::engine::normalize_path_sep(path), true)
        }
        Some(path) => (path, true),
        None if cfg!(windows) => {
            (format!("{home}/.local/bin/codebase-memory-mcp.exe"), false)
        }
        None => (format!("{home}/.local/bin/codebase-memory-mcp"), false),
    }
}
