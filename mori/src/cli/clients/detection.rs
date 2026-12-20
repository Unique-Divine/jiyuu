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

pub use super::path_search::{agent_cli_exists, find_cli};

use super::path_search::env;
use std::ffi::{CStr, CString, c_char, c_int};
use std::path::Path;

const PATH_CAP: usize = 1024;

fn bounded(value: String) -> Option<String> {
    (value.len() < PATH_CAP && !value.is_empty()).then_some(value)
}

fn truncated(mut value: String) -> String {
    if value.len() >= PATH_CAP {
        let mut end = PATH_CAP - 1;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
    }
    value
}

fn custom(name: &CStr) -> Option<String> {
    env(name).and_then(bounded)
}

pub fn dir_exists(path: &str) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        return meta.file_attributes() & 0x10 != 0;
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

fn exists(path: &str) -> bool {
    #[cfg(windows)]
    {
        Path::new(path).symlink_metadata().is_ok()
    }
    #[cfg(unix)]
    {
        Path::new(path).exists()
    }
}

fn simple_home(name: &CStr, home: &str, suffix: &str) -> String {
    custom(name).unwrap_or_else(|| {
        if home.is_empty() {
            String::new()
        } else {
            truncated(format!("{home}{suffix}"))
        }
    })
}

pub fn claude_config_dir(home_dir: &str) -> String {
    simple_home(c"CLAUDE_CONFIG_DIR", home_dir, "/.claude")
}

pub fn claude_user_root(home_dir: &str) -> String {
    simple_home(c"CLAUDE_CONFIG_DIR", home_dir, "")
}

pub fn codex_config_dir(home_dir: &str) -> String {
    simple_home(c"CODEX_HOME", home_dir, "/.codex")
}

pub fn zed_config_dir(home_dir: &str) -> String {
    if home_dir.is_empty() {
        return String::new();
    }
    if cfg!(target_os = "macos") {
        truncated(format!("{home_dir}/Library/Application Support/Zed"))
    } else if cfg!(windows) {
        truncated(format!("{home_dir}/AppData/Roaming/Zed"))
    } else if let Some(xdg) = custom(c"XDG_CONFIG_HOME") {
        truncated(format!("{xdg}/zed"))
    } else {
        truncated(format!("{home_dir}/.config/zed"))
    }
}

pub fn zed_instructions_path(home_dir: &str) -> String {
    let suffix = if cfg!(windows) {
        "AppData/Roaming/Zed/AGENTS.md"
    } else {
        ".config/zed/AGENTS.md"
    };
    truncated(format!("{home_dir}/{suffix}"))
}

pub fn expand_user_path(home_dir: &str, value: &str) -> Option<String> {
    if home_dir.is_empty() || value.is_empty() {
        return None;
    }
    if value == "~" {
        bounded(home_dir.to_owned())
    } else if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        bounded(format!("{home_dir}/{rest}"))
    } else if value.starts_with('/')
        || (value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && matches!(value.as_bytes().get(1..3), Some(b":/" | b":\\")))
    {
        bounded(value.to_owned())
    } else {
        None
    }
}

fn env_home(name: &CStr, home: &str, fallback: &str) -> String {
    custom(name)
        .and_then(|value| expand_user_path(home, &value))
        .or_else(|| bounded(format!("{home}/{fallback}")))
        .unwrap_or_default()
}

pub fn kiro_home_dir(home_dir: &str) -> String {
    env_home(c"KIRO_HOME", home_dir, ".kiro")
}

pub fn hermes_home_dir_for(home_dir: &str, windows: bool) -> String {
    let native = truncated(format!("{home_dir}/AppData/Local/hermes"));
    let legacy = truncated(format!("{home_dir}/.hermes"));
    let suffix = if windows && (dir_exists(&native) || !dir_exists(&legacy)) {
        "AppData/Local/hermes"
    } else {
        ".hermes"
    };
    env_home(c"HERMES_HOME", home_dir, suffix)
}

pub fn hermes_home_dir(home_dir: &str) -> String {
    hermes_home_dir_for(home_dir, cfg!(windows))
}

pub fn qwen_home_dir(home_dir: &str) -> String {
    env_home(c"QWEN_HOME", home_dir, ".qwen")
}

pub fn cline_root_dir(home_dir: &str) -> String {
    bounded(format!("{home_dir}/.cline")).unwrap_or_default()
}

pub fn cline_data_dir(home_dir: &str) -> String {
    env_home(c"CLINE_DATA_DIR", home_dir, ".cline/data")
}

pub fn openclaw_internal_home(home_dir: &str) -> Option<String> {
    match custom(c"OPENCLAW_HOME") {
        Some(value) => expand_user_path(home_dir, &value),
        None => bounded(home_dir.to_owned()),
    }
}

fn openclaw_profile_suffix() -> Option<String> {
    let profile = env(c"OPENCLAW_PROFILE").filter(|value| {
        !value.is_empty() && value.len() < 256 && value != "default"
    });
    let Some(profile) = profile else {
        return Some(String::new());
    };
    profile
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        .then(|| format!("-{profile}"))
}

pub fn openclaw_state_dir(home_dir: &str) -> Option<String> {
    let internal = openclaw_internal_home(home_dir)?;
    if let Some(value) = custom(c"OPENCLAW_STATE_DIR") {
        return expand_user_path(&internal, &value);
    }
    bounded(format!(
        "{internal}/.openclaw{}",
        openclaw_profile_suffix()?
    ))
}

pub fn openclaw_config_path(home_dir: &str) -> Option<String> {
    let internal = openclaw_internal_home(home_dir)?;
    if let Some(value) = custom(c"OPENCLAW_CONFIG_PATH") {
        return expand_user_path(&internal, &value);
    }
    bounded(format!("{}/openclaw.json", openclaw_state_dir(home_dir)?))
}

unsafe extern "C" {
    fn cbm_json_like_get_string_at_path(
        file: *const c_char,
        path: *const *const c_char,
        count: usize,
        key: *const c_char,
        value: *mut *mut c_char,
    ) -> c_int;
}

fn config_string(
    config: &str,
    path: &[&CStr],
    key: &CStr,
) -> Result<Option<String>, ()> {
    let file = CString::new(config).map_err(|_| ())?;
    let mut segments: Vec<_> = path.iter().map(|part| part.as_ptr()).collect();
    // The root still needs a readable, non-null path array.
    segments.push(std::ptr::null());
    let mut value = std::ptr::null_mut();
    // SAFETY: strings and path segments are readable and value is writable.
    let rc = unsafe {
        cbm_json_like_get_string_at_path(
            file.as_ptr(),
            segments.as_ptr(),
            path.len(),
            key.as_ptr(),
            &mut value,
        )
    };
    if rc == 1 {
        return Ok(None);
    }
    if rc != 0 || value.is_null() {
        return Err(());
    }
    // SAFETY: successful lookup returns a malloc-owned C string.
    let content = unsafe { CStr::from_ptr(value) }
        .to_str()
        .map(str::to_owned)
        .map_err(|_| ());
    // SAFETY: caller owns the returned memory.
    unsafe { libc::free(value.cast()) };
    content.map(Some)
}

pub fn openclaw_workspace_path(
    home_dir: &str,
    config_path: &str,
) -> Option<String> {
    let internal = openclaw_internal_home(home_dir)?;
    if let Some(value) =
        config_string(config_path, &[c"agents", c"defaults"], c"workspace")
            .ok()?
    {
        return expand_user_path(&internal, &value);
    }
    if config_string(config_path, &[], c"$include").ok()?.is_some() {
        return None;
    }
    if let Some(value) = custom(c"OPENCLAW_WORKSPACE_DIR") {
        return expand_user_path(&internal, &value);
    }
    let suffix = openclaw_profile_suffix()?;
    if suffix.len() >= 256 {
        return None;
    }
    bounded(format!("{internal}/.openclaw/workspace{suffix}"))
}

pub fn opencode_config_path(home_dir: &str) -> String {
    if let Some(value) = custom(c"OPENCODE_CONFIG") {
        return value;
    }
    let candidate = format!("{home_dir}/.config/opencode/opencode.jsonc");
    if candidate.len() < PATH_CAP && exists(&candidate) {
        return candidate;
    }
    truncated(format!("{home_dir}/.config/opencode/opencode.json"))
}

pub fn copilot_config_dir(home_dir: &str) -> String {
    simple_home(c"COPILOT_HOME", home_dir, "/.copilot")
}

pub fn crush_config_path(home_dir: &str) -> String {
    custom(c"CRUSH_GLOBAL_CONFIG").unwrap_or_else(|| {
        truncated(format!("{home_dir}/.config/crush/crush.json"))
    })
}

pub fn goose_config_dir(home_dir: &str) -> String {
    let suffix = if cfg!(windows) {
        "AppData/Roaming/Block/goose/config"
    } else {
        ".config/goose"
    };
    truncated(format!("{home_dir}/{suffix}"))
}

pub fn vibe_config_dir(home_dir: &str) -> String {
    simple_home(c"VIBE_HOME", home_dir, "/.vibe")
}

pub fn grok_config_dir(home_dir: &str) -> String {
    simple_home(c"GROK_HOME", home_dir, "/.grok")
}

pub fn claude_code_detected(home_dir: &str) -> bool {
    let config = claude_config_dir(home_dir);
    let user_root = claude_user_root(home_dir);
    let file = |root: &str, suffix: &str| {
        !root.is_empty()
            && bounded(format!("{root}/{suffix}"))
                .is_some_and(|path| exists(&path))
    };
    file(&config, "settings.json")
        || file(&user_root, ".claude.json")
        || agent_cli_exists("claude", home_dir)
}

pub fn opencode_detected(home_dir: &str) -> bool {
    exists(&opencode_config_path(home_dir))
        || agent_cli_exists("opencode", home_dir)
        || dir_exists(&truncated(format!("{home_dir}/.config/opencode")))
        || custom(c"OPENCODE_CONFIG_DIR").is_some_and(|path| dir_exists(&path))
        || dir_exists(&truncated(format!("{home_dir}/.local/share/opencode")))
}

pub fn detect_agents(home_dir: &str) -> DetectedAgents {
    if home_dir.is_empty() {
        return DetectedAgents::default();
    }
    let home_path = |suffix: &str| truncated(format!("{home_dir}/{suffix}"));
    let dir = |suffix: &str| dir_exists(&home_path(suffix));
    let cli = |name: &str| agent_cli_exists(name, home_dir);
    let vscode_root = if cfg!(target_os = "macos") {
        "Library/Application Support/Code/User"
    } else if cfg!(windows) {
        "AppData/Roaming/Code/User"
    } else {
        ".config/Code/User"
    };
    let kiro = kiro_home_dir(home_dir);
    let hermes = hermes_home_dir(home_dir);
    let qwen = qwen_home_dir(home_dir);
    let copilot = copilot_config_dir(home_dir);
    let copilot_file =
        |name: &str| exists(&truncated(format!("{copilot}/{name}")));
    DetectedAgents {
        claude_code: claude_code_detected(home_dir),
        codex: dir_exists(&codex_config_dir(home_dir)),
        antigravity: dir(".gemini/antigravity-cli") || cli("antigravity"),
        gemini: exists(&home_path(".gemini/settings.json")) || cli("gemini"),
        zed: dir_exists(&zed_config_dir(home_dir)),
        opencode: opencode_detected(home_dir),
        aider: cli("aider"),
        kilocode: dir(&format!(
            "{vscode_root}/globalStorage/kilocode.kilo-code"
        )) || dir(".config/kilo")
            || cli("kilo"),
        vscode: dir(vscode_root),
        cursor: dir(".cursor"),
        windsurf: dir(".codeium/windsurf"),
        augment: dir(".augment") || cli("auggie"),
        openclaw: openclaw_config_path(home_dir)
            .is_some_and(|path| exists(&path))
            || openclaw_state_dir(home_dir)
                .is_some_and(|path| dir_exists(&path))
            || cli("openclaw"),
        kiro: !kiro.is_empty()
            && (dir_exists(&kiro) || cli("kiro-cli") || cli("kiro")),
        junie: dir(".junie"),
        hermes: !hermes.is_empty() && (dir_exists(&hermes) || cli("hermes")),
        openhands: dir(".openhands") || cli("openhands"),
        cline: dir_exists(&cline_root_dir(home_dir))
            || dir_exists(&cline_data_dir(home_dir))
            || cli("cline"),
        warp: dir(".warp")
            || (cfg!(all(not(target_os = "macos"), not(windows)))
                && dir(".config/warp-terminal"))
            || cli("oz")
            || cli("oz-preview")
            || cli("warp-cli"),
        qwen: !qwen.is_empty() && (dir_exists(&qwen) || cli("qwen")),
        copilot_cli: copilot_file("mcp-config.json")
            || copilot_file("copilot-instructions.md")
            || cli("copilot"),
        factory_droid: dir(".factory") || cli("droid"),
        crush: exists(&crush_config_path(home_dir))
            || cli("crush")
            || dir(".config/crush"),
        goose: dir_exists(&goose_config_dir(home_dir)) || cli("goose"),
        mistral_vibe: dir_exists(&vibe_config_dir(home_dir)) || cli("vibe"),
        grok: dir_exists(&grok_config_dir(home_dir)) || cli("grok"),
    }
}

#[cfg(test)]
#[path = "detection_test.rs"]
mod tests;
