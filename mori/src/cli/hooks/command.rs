//! Hook command strings written into client settings.
//!
//! `cli.c` defines these outside the hook range (3418-3520 and 4338-4425).
//! They are ported here because every hook is identified by the exact
//! command bytes they produce.

use super::quote::{powershell_quote_word, shell_quote_word};
use super::{BUF_1K, BUF_8K, ClaudeContext, HookError, HookResult, fit};

/// `'<binary>' hook-augment`.
pub fn build_augment_command(binary_path: &str) -> HookResult<String> {
    let quoted = shell_quote_word(binary_path, BUF_8K)?;
    fit(format!("{quoted} hook-augment"), BUF_8K)
}

/// `'<binary>' hook-augment --dialect <dialect>` for a known dialect.
pub fn build_augment_dialect_command(
    binary_path: &str,
    dialect: &str,
) -> HookResult<String> {
    const DIALECTS: [&str; 9] = [
        "hermes", "qoder", "kimi", "devin", "cline", "gemini", "qwen",
        "factory", "augment",
    ];
    if !DIALECTS.contains(&dialect) {
        return Err(HookError);
    }
    let base = build_augment_command(binary_path)?;
    fit(format!("{base} --dialect {dialect}"), BUF_8K)
}

/// `& '<binary>' hook-augment` for PowerShell.
pub fn build_augment_command_windows(binary_path: &str) -> HookResult<String> {
    let quoted = powershell_quote_word(binary_path, BUF_8K)?;
    fit(format!("& {quoted} hook-augment"), BUF_8K)
}

/// A dialect hook command and the shell selector that goes with it. The
/// shell is empty on POSIX and `powershell` on Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialectCommand {
    pub command: String,
    pub shell: String,
}

impl DialectCommand {
    /// The `shell` value to write, or `None` when the client's default
    /// shell runs the command.
    pub fn shell(&self) -> Option<&str> {
        (!self.shell.is_empty()).then_some(self.shell.as_str())
    }
}

fn build_dialect_hook_command(
    binary_path: &str,
    dialect: &str,
    windows: bool,
) -> HookResult<DialectCommand> {
    if !windows {
        return Ok(DialectCommand {
            command: build_augment_dialect_command(binary_path, dialect)?,
            shell: String::new(),
        });
    }
    let base = build_augment_command_windows(binary_path)?;
    Ok(DialectCommand {
        command: fit(format!("{base} --dialect {dialect}"), BUF_8K)?,
        shell: "powershell".to_owned(),
    })
}

/// Qwen takes one command and an optional shell selector. The platform is
/// an argument so the Windows shape can be checked on any host.
pub fn build_qwen_hook_command(
    binary_path: &str,
    windows: bool,
) -> HookResult<DialectCommand> {
    build_dialect_hook_command(binary_path, "qwen", windows)
}

pub fn build_qoder_hook_command(
    binary_path: &str,
    windows: bool,
) -> HookResult<DialectCommand> {
    build_dialect_hook_command(binary_path, "qoder", windows)
}

fn hook_script_name_safe(script_name: &str) -> bool {
    !script_name.is_empty()
        && script_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn set(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

fn quoted_script_path(
    config_dir: &str,
    script_name: &str,
) -> HookResult<String> {
    let path = fit(format!("{config_dir}/hooks/{script_name}"), BUF_1K)?;
    shell_quote_word(&path, BUF_8K)
}

/// The command Claude Code runs for one hook script under its config dir.
///
/// POSIX embeds a quoted absolute custom config path or a portable `$HOME`
/// path. Windows invokes `cmd.exe` so the hook also works when Claude falls
/// back from Git Bash to PowerShell, and leaves the custom path for
/// `cmd.exe` to expand so user path bytes never become shell source.
pub fn build_claude_hook_command(
    script_name: &str,
    config_dir: Option<&str>,
    windows: bool,
) -> HookResult<String> {
    if !hook_script_name_safe(script_name) {
        return Err(HookError);
    }
    if windows {
        let base = if set(config_dir).is_some() {
            "%CLAUDE_CONFIG_DIR%"
        } else {
            "%USERPROFILE%\\.claude"
        };
        return fit(
            format!(
                "cmd.exe /d /v:off /s /c '\"\"{base}\\hooks\\{script_name}\"\"'"
            ),
            BUF_8K,
        );
    }
    match set(config_dir) {
        Some(config_dir) => quoted_script_path(config_dir, script_name),
        None => fit(format!("\"$HOME/.claude/hooks/{script_name}\""), BUF_8K),
    }
}

/// `build_claude_hook_command` for the platform this binary runs on.
pub fn resolve_hook_command(
    context: &ClaudeContext<'_>,
    script_name: &str,
) -> HookResult<String> {
    if context.config_dir.is_some_and(|dir| dir.to_str().is_none()) {
        if !hook_script_name_safe(script_name) {
            return Err(HookError);
        }
        return fit(
            format!("\"$CLAUDE_CONFIG_DIR/hooks/{script_name}\""),
            BUF_8K,
        );
    }
    build_claude_hook_command(
        script_name,
        context.config_dir.and_then(std::ffi::OsStr::to_str),
        cfg!(windows),
    )
}

/// The shell-quoted form shipped before the Windows `cmd.exe` wrapper. It
/// is an ownership identity only and is never written.
pub fn resolve_previous_hook_command(
    context: &ClaudeContext<'_>,
    script_name: &str,
) -> HookResult<String> {
    if context.config_dir.is_some_and(|dir| dir.to_str().is_none()) {
        return resolve_hook_command(context, script_name);
    }
    build_claude_hook_command(
        script_name,
        context.config_dir.and_then(std::ffi::OsStr::to_str),
        false,
    )
}

/// The unquoted form shipped before hook paths were shell quoted. It is an
/// ownership identity only and is never written.
pub fn resolve_released_hook_command(
    context: &ClaudeContext<'_>,
    script_name: &str,
) -> HookResult<String> {
    if script_name.is_empty() {
        return Err(HookError);
    }
    if context.config_dir.is_some_and(|dir| dir.to_str().is_none()) {
        return resolve_hook_command(context, script_name);
    }
    let command = match set(context.config_dir.and_then(std::ffi::OsStr::to_str))
    {
        Some(config_dir) => format!("{config_dir}/hooks/{script_name}"),
        None => format!("~/.claude/hooks/{script_name}"),
    };
    fit(command, BUF_8K)
}

/// `$CLAUDE_CONFIG_DIR`, else `<home>/.claude`, else empty. Like the C
/// `snprintf` into a 1 KiB buffer, a longer result is cut, not refused.
#[cfg(test)]
pub fn claude_config_dir(context: &ClaudeContext<'_>, home: &str) -> String {
    claude_config_dir_path(context, home)
        .to_string_lossy()
        .into_owned()
}

pub(super) fn claude_config_dir_path(
    context: &ClaudeContext<'_>,
    home: &(impl AsRef<std::path::Path> + ?Sized),
) -> std::path::PathBuf {
    let home = home.as_ref().as_os_str();
    let dir = match context.config_dir.filter(|dir| !dir.is_empty()) {
        Some(config_dir) => config_dir.to_owned(),
        None if !home.is_empty() => {
            let mut dir = home.to_owned();
            dir.push("/.claude");
            dir
        }
        None => std::ffi::OsString::new(),
    };
    if dir.len() < BUF_1K {
        return dir.into();
    }
    if let Some(text) = dir.to_str() {
        let mut end = BUF_1K - 1;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].into();
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(&dir.as_encoded_bytes()[..BUF_1K - 1]).into()
    }
    #[cfg(windows)]
    {
        std::path::PathBuf::new()
    }
}

pub(super) fn config_child_path(
    base: &std::path::Path,
    suffix: &str,
) -> HookResult<std::path::PathBuf> {
    let mut path = base.as_os_str().to_owned();
    path.push("/");
    path.push(suffix);
    if path.len() >= BUF_1K {
        Err(HookError)
    } else {
        Ok(path.into())
    }
}

#[cfg(test)]
#[path = "command_test.rs"]
mod tests;
