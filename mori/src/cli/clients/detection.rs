#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DetectedAgents {
    pub claude_code: bool,
    pub codex: bool,
    pub gemini: bool,
    pub zed: bool,
    pub opencode: bool,
    pub antigravity: bool,
    pub aider: bool,
    pub kilocode: bool,
    pub vscode: bool,
    pub cursor: bool,
    pub windsurf: bool,
    pub augment: bool,
    pub openclaw: bool,
    pub kiro: bool,
    pub junie: bool,
    pub hermes: bool,
    pub openhands: bool,
    pub cline: bool,
    pub warp: bool,
    pub qwen: bool,
    pub copilot_cli: bool,
    pub factory_droid: bool,
    pub crush: bool,
    pub goose: bool,
    pub mistral_vibe: bool,
    pub grok: bool,
}

use super::path_search::agent_cli_exists_bytes;
pub use super::path_search::{agent_cli_exists, find_cli};
use std::path::{Path, PathBuf};

const PATH_CAP: usize = 1024;

/// The resolvers on raw bytes, as the C had them: a variable's value is used
/// byte for byte, so a Unix directory whose name is not UTF-8 still resolves.
mod raw {
    use super::super::path_search::env_bytes;
    use super::PATH_CAP;
    use std::ffi::{CStr, CString};
    use std::path::Path;

    #[cfg(unix)]
    fn as_path(path: &[u8]) -> Option<&Path> {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(std::ffi::OsStr::from_bytes(path)))
    }

    // Windows file names are UTF-16, so other bytes name no file there.
    #[cfg(windows)]
    fn as_path(path: &[u8]) -> Option<&Path> {
        std::str::from_utf8(path).ok().map(Path::new)
    }

    pub(super) fn bounded(value: Vec<u8>) -> Option<Vec<u8>> {
        (value.len() < PATH_CAP && !value.is_empty()).then_some(value)
    }

    pub(super) fn truncated(mut value: Vec<u8>) -> Vec<u8> {
        if value.len() >= PATH_CAP {
            let mut end = PATH_CAP - 1;
            // Do not cut a UTF-8 sequence in half.
            while end > 0 && value[end] & 0xc0 == 0x80 {
                end -= 1;
            }
            value.truncate(end);
        }
        value
    }

    pub(super) fn custom(name: &CStr) -> Option<Vec<u8>> {
        env_bytes(name).and_then(bounded)
    }

    pub(super) fn dir_exists(path: &[u8]) -> bool {
        let Some(path) = as_path(path) else {
            return false;
        };
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x10 != 0
        }
        #[cfg(unix)]
        if meta.is_dir() {
            return true;
        }
        #[cfg(unix)]
        if meta.file_type().is_symlink() {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            let self_uid = unsafe { libc::geteuid() };
            return meta.uid() == self_uid
                && std::fs::metadata(path).is_ok_and(|target| {
                    target.is_dir() && target.uid() == self_uid
                });
        }
        #[cfg(unix)]
        false
    }

    pub(super) fn exists(path: &[u8]) -> bool {
        let Some(path) = as_path(path) else {
            return false;
        };
        #[cfg(windows)]
        {
            path.symlink_metadata().is_ok()
        }
        #[cfg(unix)]
        {
            path.exists()
        }
    }

    fn simple_home(name: &CStr, home: &[u8], suffix: &str) -> Vec<u8> {
        custom(name).unwrap_or_else(|| {
            if home.is_empty() {
                Vec::new()
            } else {
                truncated([home, suffix.as_bytes()].concat())
            }
        })
    }

    pub(super) fn claude_config_dir(home: &[u8]) -> Vec<u8> {
        simple_home(c"CLAUDE_CONFIG_DIR", home, "/.claude")
    }

    pub(super) fn claude_user_root(home: &[u8]) -> Vec<u8> {
        simple_home(c"CLAUDE_CONFIG_DIR", home, "")
    }

    pub(super) fn codex_config_dir(home: &[u8]) -> Vec<u8> {
        simple_home(c"CODEX_HOME", home, "/.codex")
    }

    pub(super) fn zed_config_dir(home: &[u8]) -> Vec<u8> {
        if home.is_empty() {
            return Vec::new();
        }
        if cfg!(target_os = "macos") {
            truncated([home, b"/Library/Application Support/Zed"].concat())
        } else if cfg!(windows) {
            truncated([home, b"/AppData/Roaming/Zed"].concat())
        } else if let Some(xdg) = custom(c"XDG_CONFIG_HOME") {
            truncated([&xdg, &b"/zed"[..]].concat())
        } else {
            truncated([home, b"/.config/zed"].concat())
        }
    }

    pub(super) fn expand_user_path(
        home: &[u8],
        value: &[u8],
    ) -> Option<Vec<u8>> {
        if home.is_empty() || value.is_empty() {
            return None;
        }
        if value == b"~" {
            bounded(home.to_vec())
        } else if let Some(rest) = value
            .strip_prefix(b"~/")
            .or_else(|| value.strip_prefix(b"~\\"))
        {
            bounded([home, b"/", rest].concat())
        } else if value.starts_with(b"/")
            || (value.first().is_some_and(u8::is_ascii_alphabetic)
                && matches!(value.get(1..3), Some(b":/" | b":\\")))
        {
            bounded(value.to_vec())
        } else {
            None
        }
    }

    fn env_home(name: &CStr, home: &[u8], fallback: &str) -> Vec<u8> {
        custom(name)
            .and_then(|value| expand_user_path(home, &value))
            .or_else(|| bounded([home, b"/", fallback.as_bytes()].concat()))
            .unwrap_or_default()
    }

    pub(super) fn kiro_home_dir(home: &[u8]) -> Vec<u8> {
        env_home(c"KIRO_HOME", home, ".kiro")
    }

    pub(super) fn hermes_home_dir_for(home: &[u8], windows: bool) -> Vec<u8> {
        let native = truncated([home, b"/AppData/Local/hermes"].concat());
        let legacy = truncated([home, b"/.hermes"].concat());
        let suffix = if windows && (dir_exists(&native) || !dir_exists(&legacy))
        {
            "AppData/Local/hermes"
        } else {
            ".hermes"
        };
        env_home(c"HERMES_HOME", home, suffix)
    }

    pub(super) fn qwen_home_dir(home: &[u8]) -> Vec<u8> {
        env_home(c"QWEN_HOME", home, ".qwen")
    }

    pub(super) fn cline_data_dir(home: &[u8]) -> Vec<u8> {
        env_home(c"CLINE_DATA_DIR", home, ".cline/data")
    }

    pub(super) fn openclaw_internal_home(home: &[u8]) -> Option<Vec<u8>> {
        match custom(c"OPENCLAW_HOME") {
            Some(value) => expand_user_path(home, &value),
            None => bounded(home.to_vec()),
        }
    }

    fn openclaw_profile_suffix() -> Option<Vec<u8>> {
        let profile = env_bytes(c"OPENCLAW_PROFILE").filter(|value| {
            !value.is_empty() && value.len() < 256 && value != b"default"
        });
        let Some(profile) = profile else {
            return Some(Vec::new());
        };
        profile
            .iter()
            .all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
            })
            .then(|| [b"-", &profile[..]].concat())
    }

    pub(super) fn openclaw_state_dir(home: &[u8]) -> Option<Vec<u8>> {
        let internal = openclaw_internal_home(home)?;
        if let Some(value) = custom(c"OPENCLAW_STATE_DIR") {
            return expand_user_path(&internal, &value);
        }
        bounded(
            [&internal[..], b"/.openclaw", &openclaw_profile_suffix()?].concat(),
        )
    }

    pub(super) fn openclaw_config_path(home: &[u8]) -> Option<Vec<u8>> {
        let internal = openclaw_internal_home(home)?;
        if let Some(value) = custom(c"OPENCLAW_CONFIG_PATH") {
            return expand_user_path(&internal, &value);
        }
        bounded([&openclaw_state_dir(home)?[..], b"/openclaw.json"].concat())
    }

    fn config_string(
        config: &[u8],
        path: &[&str],
        key: &str,
    ) -> Result<Option<Vec<u8>>, ()> {
        let file = CString::new(config).map_err(|_| ())?;
        let Some(mut value) =
            crate::config_json_like::get_path_string_at_path(&file, path, key)
                .map_err(|_| ())?
        else {
            return Ok(None);
        };
        // The C caller read the value as a C string, which ends at a NUL.
        if let Some(end) = value.iter().position(|&byte| byte == 0) {
            value.truncate(end);
        }
        Ok(Some(value))
    }

    pub(super) fn openclaw_workspace_path(
        home: &[u8],
        config_path: &[u8],
    ) -> Option<Vec<u8>> {
        let internal = openclaw_internal_home(home)?;
        if let Some(value) =
            config_string(config_path, &["agents", "defaults"], "workspace")
                .ok()?
        {
            return expand_user_path(&internal, &value);
        }
        if config_string(config_path, &[], "$include").ok()?.is_some() {
            return None;
        }
        if let Some(value) = custom(c"OPENCLAW_WORKSPACE_DIR") {
            return expand_user_path(&internal, &value);
        }
        let suffix = openclaw_profile_suffix()?;
        if suffix.len() >= 256 {
            return None;
        }
        bounded([&internal[..], b"/.openclaw/workspace", &suffix].concat())
    }

    pub(super) fn opencode_config_path(home: &[u8]) -> Vec<u8> {
        if let Some(value) = custom(c"OPENCODE_CONFIG") {
            return value;
        }
        let candidate = [home, b"/.config/opencode/opencode.jsonc"].concat();
        if candidate.len() < PATH_CAP && exists(&candidate) {
            return candidate;
        }
        truncated([home, b"/.config/opencode/opencode.json"].concat())
    }

    pub(super) fn copilot_config_dir(home: &[u8]) -> Vec<u8> {
        simple_home(c"COPILOT_HOME", home, "/.copilot")
    }

    pub(super) fn crush_config_path(home: &[u8]) -> Vec<u8> {
        custom(c"CRUSH_GLOBAL_CONFIG").unwrap_or_else(|| {
            truncated([home, b"/.config/crush/crush.json"].concat())
        })
    }

    pub(super) fn vibe_config_dir(home: &[u8]) -> Vec<u8> {
        simple_home(c"VIBE_HOME", home, "/.vibe")
    }

    pub(super) fn grok_config_dir(home: &[u8]) -> Vec<u8> {
        simple_home(c"GROK_HOME", home, "/.grok")
    }
}

// Text callers require UTF-8. Filesystem callers use os_path instead.
fn text(path: Vec<u8>) -> Option<String> {
    String::from_utf8(path).ok()
}

fn bounded(value: String) -> Option<String> {
    raw::bounded(value.into_bytes()).and_then(text)
}

fn truncated(mut value: String) -> String {
    // `raw::truncated` cuts between characters, so this is the same cut.
    value.truncate(raw::truncated(value.clone().into_bytes()).len());
    value
}

pub fn dir_exists(path: &str) -> bool {
    raw::dir_exists(path.as_bytes())
}

fn exists(path: &str) -> bool {
    raw::exists(path.as_bytes())
}

pub fn claude_config_dir(home_dir: &str) -> Option<String> {
    text(raw::claude_config_dir(home_dir.as_bytes()))
}

pub fn claude_user_root(home_dir: &str) -> Option<String> {
    text(raw::claude_user_root(home_dir.as_bytes()))
}

pub fn codex_config_dir(home_dir: &str) -> Option<String> {
    text(raw::codex_config_dir(home_dir.as_bytes()))
}

pub fn zed_config_dir(home_dir: &str) -> Option<String> {
    text(raw::zed_config_dir(home_dir.as_bytes()))
}

pub fn zed_instructions_path(home_dir: impl AsRef<Path>) -> PathBuf {
    let suffix = if cfg!(windows) {
        "AppData/Roaming/Zed/AGENTS.md"
    } else {
        ".config/zed/AGENTS.md"
    };
    home_child(os(&home_dir), suffix)
}

pub fn expand_user_path(home_dir: &str, value: &str) -> Option<String> {
    raw::expand_user_path(home_dir.as_bytes(), value.as_bytes()).and_then(text)
}

pub fn kiro_home_dir(home_dir: &str) -> Option<String> {
    text(raw::kiro_home_dir(home_dir.as_bytes()))
}

pub fn hermes_home_dir_for(home_dir: &str, windows: bool) -> Option<String> {
    text(raw::hermes_home_dir_for(home_dir.as_bytes(), windows))
}

pub fn hermes_home_dir(home_dir: &str) -> Option<String> {
    hermes_home_dir_for(home_dir, cfg!(windows))
}

pub fn qwen_home_dir(home_dir: &str) -> Option<String> {
    text(raw::qwen_home_dir(home_dir.as_bytes()))
}

pub fn cline_root_dir(home_dir: impl AsRef<Path>) -> PathBuf {
    raw::bounded([os(&home_dir), b"/.cline"].concat())
        .and_then(os_path)
        .unwrap_or_default()
}

/// The home as the bytes the resolvers work on.
fn os(home: &impl AsRef<Path>) -> &[u8] {
    home.as_ref().as_os_str().as_encoded_bytes()
}

/// `{home}/{suffix}` cut to the C path buffer.
fn home_child(home: &[u8], suffix: &str) -> PathBuf {
    os_path(raw::truncated([home, b"/", suffix.as_bytes()].concat()))
        .unwrap_or_default()
}

pub(crate) fn os_path(bytes: Vec<u8>) -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(std::ffi::OsString::from_vec(bytes).into())
    }
    #[cfg(windows)]
    {
        String::from_utf8(bytes).ok().map(Into::into)
    }
}

pub fn expand_user_path_native(
    home: &Path,
    value: &std::ffi::OsStr,
) -> Option<std::ffi::OsString> {
    raw::expand_user_path(os(&home), value.as_encoded_bytes())
        .and_then(os_path)
        .map(std::path::PathBuf::into_os_string)
}

pub fn claude_config_path(
    home_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    os_path(raw::claude_config_dir(
        home_dir.as_os_str().as_encoded_bytes(),
    ))
}

pub fn claude_user_path(
    home_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    os_path(raw::claude_user_root(
        home_dir.as_os_str().as_encoded_bytes(),
    ))
}

pub fn codex_user_path(
    home_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    os_path(raw::codex_config_dir(
        home_dir.as_os_str().as_encoded_bytes(),
    ))
}

pub fn codex_user_detected(home_dir: &std::path::Path) -> bool {
    let home = home_dir.as_os_str().as_encoded_bytes();
    raw::dir_exists(&raw::codex_config_dir(home))
        || super::path_search::agent_cli_exists_bytes(b"codex", home)
}

pub fn claude_user_detected(home_dir: &std::path::Path) -> bool {
    claude_detected_bytes(home_dir.as_os_str().as_encoded_bytes())
}

pub fn qwen_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::qwen_home_dir(os(&home_dir)))
}

pub fn openclaw_config_file(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    raw::openclaw_config_path(os(&home_dir)).and_then(os_path)
}

pub fn openclaw_workspace_dir(
    home_dir: impl AsRef<Path>,
    config_path: &std::path::Path,
) -> Option<std::path::PathBuf> {
    raw::openclaw_workspace_path(
        os(&home_dir),
        config_path.as_os_str().as_encoded_bytes(),
    )
    .and_then(os_path)
}

pub fn kiro_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::kiro_home_dir(os(&home_dir)))
}

pub fn copilot_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::copilot_config_dir(os(&home_dir)))
}

pub fn vibe_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::vibe_config_dir(os(&home_dir)))
}

pub fn grok_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::grok_config_dir(os(&home_dir)))
}

pub fn hermes_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::hermes_home_dir_for(os(&home_dir), cfg!(windows)))
}

pub fn zed_config_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::zed_config_dir(os(&home_dir)))
}

pub fn cline_data_path(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::cline_data_dir(os(&home_dir)))
}

pub fn opencode_config_file(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::opencode_config_path(os(&home_dir)))
}

pub fn crush_config_file(
    home_dir: impl AsRef<Path>,
) -> Option<std::path::PathBuf> {
    os_path(raw::crush_config_path(os(&home_dir)))
}

pub fn cline_data_dir(home_dir: &str) -> Option<String> {
    text(raw::cline_data_dir(home_dir.as_bytes()))
}

pub fn openclaw_internal_home(home_dir: &str) -> Option<String> {
    raw::openclaw_internal_home(home_dir.as_bytes()).and_then(text)
}

pub fn openclaw_state_dir(home_dir: &str) -> Option<String> {
    raw::openclaw_state_dir(home_dir.as_bytes()).and_then(text)
}

pub fn openclaw_config_path(home_dir: &str) -> Option<String> {
    raw::openclaw_config_path(home_dir.as_bytes()).and_then(text)
}

pub fn openclaw_workspace_path(
    home_dir: &str,
    config_path: &str,
) -> Option<String> {
    raw::openclaw_workspace_path(home_dir.as_bytes(), config_path.as_bytes())
        .and_then(text)
}

pub fn opencode_config_path(home_dir: &str) -> Option<String> {
    text(raw::opencode_config_path(home_dir.as_bytes()))
}

pub fn copilot_config_dir(home_dir: &str) -> Option<String> {
    text(raw::copilot_config_dir(home_dir.as_bytes()))
}

pub fn crush_config_path(home_dir: &str) -> Option<String> {
    text(raw::crush_config_path(home_dir.as_bytes()))
}

pub fn goose_config_dir(home_dir: impl AsRef<Path>) -> PathBuf {
    let suffix = if cfg!(windows) {
        "AppData/Roaming/Block/goose/config"
    } else {
        ".config/goose"
    };
    home_child(os(&home_dir), suffix)
}

pub fn vibe_config_dir(home_dir: &str) -> Option<String> {
    text(raw::vibe_config_dir(home_dir.as_bytes()))
}

pub fn grok_config_dir(home_dir: &str) -> Option<String> {
    text(raw::grok_config_dir(home_dir.as_bytes()))
}

pub fn claude_code_detected(home_dir: impl AsRef<Path>) -> bool {
    claude_detected_bytes(os(&home_dir))
}

fn claude_detected_bytes(home: &[u8]) -> bool {
    let file = |root: Vec<u8>, suffix: &str| {
        !root.is_empty()
            && raw::bounded([&root[..], b"/", suffix.as_bytes()].concat())
                .is_some_and(|path| raw::exists(&path))
    };
    file(raw::claude_config_dir(home), "settings.json")
        || file(raw::claude_user_root(home), ".claude.json")
        || super::path_search::agent_cli_exists_bytes(b"claude", home)
}

pub fn opencode_detected(home_dir: impl AsRef<Path>) -> bool {
    let home = os(&home_dir);
    let dir = |suffix: &str| {
        raw::dir_exists(&raw::truncated([home, suffix.as_bytes()].concat()))
    };
    raw::exists(&raw::opencode_config_path(home))
        || agent_cli_exists_bytes(b"opencode", home)
        || dir("/.config/opencode")
        || raw::custom(c"OPENCODE_CONFIG_DIR")
            .is_some_and(|path| raw::dir_exists(&path))
        || dir("/.local/share/opencode")
}

pub fn detect_agents(home_dir: impl AsRef<Path>) -> DetectedAgents {
    let home = os(&home_dir);
    if home.is_empty() {
        return DetectedAgents::default();
    }
    let home_path =
        |suffix: &str| raw::truncated([home, b"/", suffix.as_bytes()].concat());
    let dir = |suffix: &str| raw::dir_exists(&home_path(suffix));
    let cli = |name: &str| agent_cli_exists_bytes(name.as_bytes(), home);
    let vscode_root = if cfg!(target_os = "macos") {
        "Library/Application Support/Code/User"
    } else if cfg!(windows) {
        "AppData/Roaming/Code/User"
    } else {
        ".config/Code/User"
    };
    let kiro = raw::kiro_home_dir(home);
    let hermes = raw::hermes_home_dir_for(home, cfg!(windows));
    let qwen = raw::qwen_home_dir(home);
    let copilot = raw::copilot_config_dir(home);
    let copilot_file = |name: &str| {
        raw::exists(&raw::truncated(
            [&copilot[..], b"/", name.as_bytes()].concat(),
        ))
    };
    DetectedAgents {
        claude_code: claude_detected_bytes(home),
        codex: raw::dir_exists(&raw::codex_config_dir(home)),
        antigravity: dir(".gemini/antigravity-cli") || cli("antigravity"),
        gemini: raw::exists(&home_path(".gemini/settings.json"))
            || cli("gemini"),
        zed: raw::dir_exists(&raw::zed_config_dir(home)),
        opencode: opencode_detected(&home_dir),
        aider: cli("aider"),
        kilocode: dir(&format!(
            "{vscode_root}/globalStorage/kilocode.kilo-code"
        )) || dir(".config/kilo")
            || cli("kilo"),
        vscode: dir(vscode_root),
        cursor: dir(".cursor"),
        windsurf: dir(".codeium/windsurf"),
        augment: dir(".augment") || cli("auggie"),
        openclaw: raw::openclaw_config_path(home)
            .is_some_and(|path| raw::exists(&path))
            || raw::openclaw_state_dir(home)
                .is_some_and(|path| raw::dir_exists(&path))
            || cli("openclaw"),
        kiro: !kiro.is_empty()
            && (raw::dir_exists(&kiro) || cli("kiro-cli") || cli("kiro")),
        junie: dir(".junie"),
        hermes: !hermes.is_empty()
            && (raw::dir_exists(&hermes) || cli("hermes")),
        openhands: dir(".openhands") || cli("openhands"),
        cline: raw::dir_exists(os(&cline_root_dir(&home_dir)))
            || raw::dir_exists(&raw::cline_data_dir(home))
            || cli("cline"),
        warp: dir(".warp")
            || (cfg!(all(not(target_os = "macos"), not(windows)))
                && dir(".config/warp-terminal"))
            || cli("oz")
            || cli("oz-preview")
            || cli("warp-cli"),
        qwen: !qwen.is_empty() && (raw::dir_exists(&qwen) || cli("qwen")),
        copilot_cli: copilot_file("mcp-config.json")
            || copilot_file("copilot-instructions.md")
            || cli("copilot"),
        factory_droid: dir(".factory") || cli("droid"),
        crush: raw::exists(&raw::crush_config_path(home))
            || cli("crush")
            || dir(".config/crush"),
        goose: raw::dir_exists(os(&goose_config_dir(&home_dir))) || cli("goose"),
        mistral_vibe: raw::dir_exists(&raw::vibe_config_dir(home))
            || cli("vibe"),
        grok: raw::dir_exists(&raw::grok_config_dir(home)) || cli("grok"),
    }
}

#[cfg(test)]
#[path = "detection_test.rs"]
mod tests;
