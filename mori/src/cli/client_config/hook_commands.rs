//! Hook command lines shared by the hook installers, and the Copilot hook
//! manifest. `None` is `CLI_ERR`: a path that cannot be quoted, or a command
//! that would not fit the C 8 KiB buffers.

use crate::config_text_edit::{self as text_edit, Ownership};

use super::json_text::json_string;
use super::{AgentEdit, CLI_BUF_8K};

// One shell word with no expansion or command substitution. A POSIX
// single-quoted string writes an apostrophe as `'\''`; PowerShell doubles
// it. Control characters are refused.
fn quote_word(value: &str, apostrophe: &str) -> Option<String> {
    let mut out = String::from("'");
    for character in value.chars() {
        match character {
            '\u{0}'..='\u{1f}' | '\u{7f}' => return None,
            '\'' => out.push_str(apostrophe),
            other => out.push(other),
        }
    }
    out.push('\'');
    (out.len() < CLI_BUF_8K).then_some(out)
}

fn shell_quote_word(value: &str) -> Option<String> {
    quote_word(value, "'\\''")
}

fn powershell_quote_word(value: &str) -> Option<String> {
    quote_word(value, "''")
}

fn fits(command: String) -> Option<String> {
    (command.len() < CLI_BUF_8K).then_some(command)
}

/// `cbm_build_augment_command`: `'<binary>' hook-augment`.
pub fn build_augment_command(binary_path: &str) -> Option<String> {
    fits(format!("{} hook-augment", shell_quote_word(binary_path)?))
}

/// `cbm_build_augment_command_windows`: `& '<binary>' hook-augment`.
pub fn build_augment_command_windows(binary_path: &str) -> Option<String> {
    fits(format!(
        "& {} hook-augment",
        powershell_quote_word(binary_path)?
    ))
}

const DIALECTS: [&str; 9] = [
    "hermes", "qoder", "kimi", "devin", "cline", "gemini", "qwen", "factory",
    "augment",
];

/// `cbm_build_augment_dialect_command`: the augment command with
/// `--dialect <dialect>`. `None` for an unknown dialect.
pub fn build_augment_dialect_command(
    binary_path: &str,
    dialect: &str,
) -> Option<String> {
    if !DIALECTS.contains(&dialect) {
        return None;
    }
    fits(format!(
        "{} --dialect {dialect}",
        build_augment_command(binary_path)?
    ))
}

/// A hook command and the shell a client must run it in. `shell` is empty
/// off Windows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DialectHookCommand {
    pub command: String,
    pub shell: &'static str,
}

/// `cbm_build_dialect_hook_command`: on Windows the PowerShell form with
/// `shell` set to `powershell`. That branch does not check the dialect name.
pub fn build_dialect_hook_command(
    binary_path: &str,
    dialect: &str,
    windows: bool,
) -> Option<DialectHookCommand> {
    if !windows {
        return Some(DialectHookCommand {
            command: build_augment_dialect_command(binary_path, dialect)?,
            shell: "",
        });
    }
    Some(DialectHookCommand {
        command: fits(format!(
            "{} --dialect {dialect}",
            build_augment_command_windows(binary_path)?
        ))?,
        shell: "powershell",
    })
}

/// `cbm_build_qwen_hook_command`.
pub fn build_qwen_hook_command(
    binary_path: &str,
    windows: bool,
) -> Option<DialectHookCommand> {
    build_dialect_hook_command(binary_path, "qwen", windows)
}

/// `cbm_build_qoder_hook_command`.
pub fn build_qoder_hook_command(
    binary_path: &str,
    windows: bool,
) -> Option<DialectHookCommand> {
    build_dialect_hook_command(binary_path, "qoder", windows)
}

/// `cbm_optional_hook_supported`: whether the installer writes a hook for
/// the client. Cline never gets one. On Windows only clients with a
/// documented shell do.
pub fn optional_hook_supported(agent_name: Option<&str>, windows: bool) -> bool {
    match agent_name {
        None | Some("cline") => false,
        Some(name) => !windows || matches!(name, "kimi" | "hermes" | "qoder"),
    }
}

/// `cbm_current_platform_is_windows`.
pub fn current_platform_is_windows() -> bool {
    cfg!(windows)
}

const COPILOT_HOOK_TIMEOUT_SEC: u32 = 5;
// Copilot's preToolUse cannot add model context, so searches are augmented
// after they run. The matcher names the Claude and the runtime tool names so
// either reading of it fires.
const COPILOT_SEARCH_MATCHER: &str =
    "Bash|Grep|Glob|bash|powershell|grep|rg|glob";

/// `cbm_build_copilot_hook_command` for `SessionStart`, `SubagentStart` or
/// `PostToolUse`.
pub fn build_copilot_hook_command(
    binary_path: &str,
    event: &str,
    powershell: bool,
) -> Option<String> {
    if !matches!(event, "SessionStart" | "SubagentStart" | "PostToolUse") {
        return None;
    }
    fits(if powershell {
        format!(
            "& {} hook-augment --event {event} --dialect copilot",
            powershell_quote_word(binary_path)?
        )
    } else {
        format!(
            "{} hook-augment --event {event} --dialect copilot",
            shell_quote_word(binary_path)?
        )
    })
}

// One event of the manifest: a key and a one-entry array, pretty-printed
// with four-space indents as yyjson writes it.
fn push_copilot_hook_event(
    out: &mut String,
    binary_path: &str,
    event_key: &str,
    event: &str,
    matcher: Option<&str>,
) -> Option<()> {
    let bash = build_copilot_hook_command(binary_path, event, false)?;
    let powershell = build_copilot_hook_command(binary_path, event, true)?;
    out.push_str(&format!(
        "        \"{event_key}\": [\n            {{\n                \
         \"type\": \"command\",\n"
    ));
    if let Some(matcher) = matcher {
        out.push_str(&format!(
            "                \"matcher\": {},\n",
            json_string(matcher)
        ));
    }
    out.push_str(&format!(
        "                \"bash\": {},\n                \"powershell\": {},\n                \
         \"timeoutSec\": {COPILOT_HOOK_TIMEOUT_SEC}\n            }}\n        ]",
        json_string(&bash),
        json_string(&powershell),
    ));
    Some(())
}

/// `cbm_build_copilot_hook_manifest`: the hooks file for `$COPILOT_HOME`.
/// Without `include_posttool` this is the lifecycle-only manifest that
/// releases up to v0.12 wrote, which upgrades and uninstalls still own.
pub fn build_copilot_hook_manifest(
    binary_path: &str,
    include_posttool: bool,
) -> Option<String> {
    // C renders all six commands before it builds either manifest.
    build_copilot_hook_command(binary_path, "PostToolUse", false)?;
    let mut out = String::from("{\n    \"version\": 1,\n    \"hooks\": {\n");
    push_copilot_hook_event(
        &mut out,
        binary_path,
        "sessionStart",
        "SessionStart",
        None,
    )?;
    out.push_str(",\n");
    push_copilot_hook_event(
        &mut out,
        binary_path,
        "subagentStart",
        "SubagentStart",
        None,
    )?;
    if include_posttool {
        out.push_str(",\n");
        push_copilot_hook_event(
            &mut out,
            binary_path,
            "PostToolUse",
            "PostToolUse",
            Some(COPILOT_SEARCH_MATCHER),
        )?;
    }
    out.push_str("\n    }\n}");
    Some(out)
}

fn copilot_manifests(binary_path: &str) -> Option<(String, String)> {
    Some((
        build_copilot_hook_manifest(binary_path, true)?,
        build_copilot_hook_manifest(binary_path, false)?,
    ))
}

/// `cbm_upsert_copilot_hooks`: write our manifest file. The current
/// manifest and the exact previous one are ours, so an upgrade replaces the
/// previous one. Any other content at that path is an error.
pub fn upsert_copilot_hooks(
    binary_path: &str,
    manifest_path: &str,
) -> AgentEdit {
    let Some((manifest, previous)) = copilot_manifests(binary_path) else {
        return AgentEdit::Error;
    };
    let migrated =
        text_edit::config_path(manifest_path.as_bytes()).and_then(|path| {
            text_edit::migrate(
                path,
                manifest.as_bytes(),
                &[previous.as_bytes()],
                None,
            )
        });
    match migrated {
        Ok(Ownership::Owned) => AgentEdit::Ok,
        Ok(Ownership::Foreign) | Err(_) => AgentEdit::Error,
    }
}

/// `cbm_remove_copilot_hooks`: delete the manifest when it is the current
/// or the previous one. Other content stays and is still `Ok`.
pub fn remove_copilot_hooks(
    manifest_path: &str,
    binary_path: &str,
) -> AgentEdit {
    let Some((manifest, previous)) = copilot_manifests(binary_path) else {
        return AgentEdit::Error;
    };
    let removed =
        text_edit::config_path(manifest_path.as_bytes()).and_then(|path| {
            text_edit::remove_document(
                path,
                manifest.as_bytes(),
                &[previous.as_bytes()],
            )
        });
    match removed {
        Ok(_) => AgentEdit::Ok,
        Err(_) => AgentEdit::Error,
    }
}

#[cfg(test)]
#[path = "hook_commands_test.rs"]
mod tests;
