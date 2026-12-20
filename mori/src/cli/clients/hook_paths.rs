//! Command identities for Claude hooks, including released ownership markers.

use super::path_search::env;

fn script_name_safe(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
        })
}

fn fit(command: String, capacity: usize) -> Option<String> {
    (command.len() < capacity && !command.is_empty()).then_some(command)
}

pub fn build_claude_hook_command(
    script_name: &str,
    config_dir: Option<&str>,
    windows: bool,
    capacity: usize,
) -> Option<String> {
    if !script_name_safe(script_name) {
        return None;
    }
    let config_dir = config_dir.filter(|path| !path.is_empty());
    if windows {
        let base = if config_dir.is_some() {
            "%CLAUDE_CONFIG_DIR%"
        } else {
            "%USERPROFILE%\\.claude"
        };
        return fit(
            format!(
                "cmd.exe /d /v:off /s /c '\"\"{base}\\hooks\\{script_name}\"\"'"
            ),
            capacity,
        );
    }
    if let Some(config_dir) = config_dir {
        let path = format!("{config_dir}/hooks/{script_name}");
        if path.len() >= 1024
            || path.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        {
            return None;
        }
        return fit(format!("'{}'", path.replace('\'', "'\\''")), capacity);
    }
    fit(format!("\"$HOME/.claude/hooks/{script_name}\""), capacity)
}

fn config_dir() -> Option<String> {
    env(c"CLAUDE_CONFIG_DIR")
        .filter(|path| !path.is_empty() && path.len() < 1024)
}

pub fn resolve_hook_command(
    script_name: &str,
    capacity: usize,
) -> Option<String> {
    build_claude_hook_command(
        script_name,
        config_dir().as_deref(),
        cfg!(windows),
        capacity,
    )
}

pub fn resolve_previous_hook_command(
    script_name: &str,
    capacity: usize,
) -> Option<String> {
    build_claude_hook_command(
        script_name,
        config_dir().as_deref(),
        false,
        capacity,
    )
}

/// Ownership identity of a released hook command.
pub fn resolve_released_hook_command(
    script_name: &str,
    capacity: usize,
) -> Option<String> {
    if script_name.is_empty() {
        return None;
    }
    let path = config_dir().unwrap_or_else(|| "~/.claude".to_owned());
    fit(format!("{path}/hooks/{script_name}"), capacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_windows_claude_hook_command_is_shell_portable() {
        assert_eq!(
            build_claude_hook_command(
                "cbm-session-reminder.cmd",
                None,
                true,
                1024
            )
            .unwrap(),
            r#"cmd.exe /d /v:off /s /c '""%USERPROFILE%\.claude\hooks\cbm-session-reminder.cmd""'"#
        );
        assert_eq!(
            build_claude_hook_command(
                "cbm-subagent-reminder.cmd",
                Some(r"C:\Users\A & B\.claude!100%"),
                true,
                1024
            )
            .unwrap(),
            r#"cmd.exe /d /v:off /s /c '""%CLAUDE_CONFIG_DIR%\hooks\cbm-subagent-reminder.cmd""'"#
        );
        assert!(
            build_claude_hook_command("../foreign.cmd", None, true, 1024)
                .is_none()
        );
    }
}
