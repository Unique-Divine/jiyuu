//! The Copilot hook manifest and the optional-hook rule. The other hook
//! command lines are in `crate::hooks`. `None` is `CLI_ERR`: a path that cannot be quoted, or a command
//! that would not fit the C 8 KiB buffers.

use crate::config_text_edit::{self as text_edit, Ownership};
use crate::hooks::{powershell_quote_word, shell_quote_word};

use super::json_text::json_string;
use super::{AgentEdit, CLI_BUF_8K};

fn fits(command: String) -> Option<String> {
    (command.len() < CLI_BUF_8K).then_some(command)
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
            powershell_quote_word(binary_path, CLI_BUF_8K).ok()?
        )
    } else {
        format!(
            "{} hook-augment --event {event} --dialect copilot",
            shell_quote_word(binary_path, CLI_BUF_8K).ok()?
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
#[cfg(test)]
pub fn upsert_copilot_hooks(
    binary_path: &str,
    manifest_path: &str,
) -> AgentEdit {
    upsert_copilot_hooks_path(binary_path, std::path::Path::new(manifest_path))
}

pub fn upsert_copilot_hooks_path(
    binary_path: &str,
    manifest_path: &std::path::Path,
) -> AgentEdit {
    let Some((manifest, previous)) = copilot_manifests(binary_path) else {
        return AgentEdit::Error;
    };
    let migrated =
        text_edit::config_path(manifest_path.as_os_str().as_encoded_bytes())
            .and_then(|path| {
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
#[cfg(test)]
pub fn remove_copilot_hooks(
    manifest_path: &str,
    binary_path: &str,
) -> AgentEdit {
    remove_copilot_hooks_path(std::path::Path::new(manifest_path), binary_path)
}

pub fn remove_copilot_hooks_path(
    manifest_path: &std::path::Path,
    binary_path: &str,
) -> AgentEdit {
    let Some((manifest, previous)) = copilot_manifests(binary_path) else {
        return AgentEdit::Error;
    };
    let removed =
        text_edit::config_path(manifest_path.as_os_str().as_encoded_bytes())
            .and_then(|path| {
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
