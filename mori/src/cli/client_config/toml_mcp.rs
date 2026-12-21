//! MCP entries and Codex hooks in TOML client configs.

use std::path::Path;

use crate::config_toml_edit::{self as toml_edit, OwnedEdit};

pub use crate::config_toml_edit::CodexHookFailure;

use super::{AgentEdit, CLI_BUF_8K, status};

const CMM_TABLE: &str = "mcp_servers.codebase-memory-mcp";
const CMM_SECTION: &str = "[mcp_servers.codebase-memory-mcp]";
const MCP_BEGIN: &str = "# >>> codebase-memory-mcp MCP >>>";
const MCP_END: &str = "# <<< codebase-memory-mcp MCP <<<";
// The marker names predate the other hook events. They stay so an upgrade
// replaces the old SessionStart-only block.
const CODEX_HOOK_BEGIN: &str = "# >>> codebase-memory-mcp SessionStart >>>";
const CODEX_HOOK_END: &str = "# <<< codebase-memory-mcp SessionStart <<<";
const BARE_AUGMENT_COMMAND: &str = "codebase-memory-mcp hook-augment";

// `text` as the C code would hold it in an 8 KiB buffer.
fn fits(text: String) -> Option<String> {
    (!text.is_empty() && text.len() < CLI_BUF_8K).then_some(text)
}

fn escaped(binary_path: &str) -> Option<String> {
    toml_edit::escape_basic_string(binary_path, CLI_BUF_8K).ok()
}

// Remove the unmarked table that releases before managed blocks wrote.
fn remove_legacy_mcp(config_path: &Path) -> toml_edit::Result<OwnedEdit> {
    toml_edit::remove_legacy_table_path(
        config_path,
        CMM_TABLE,
        MCP_BEGIN,
        MCP_END,
    )
}

// Codex and Grok share the table name and markers.
fn upsert_managed_mcp(
    binary_path: &str,
    config_path: &Path,
    env_vars: &str,
) -> AgentEdit {
    let block = escaped(binary_path).and_then(|escaped| {
        fits(format!(
            "{CMM_SECTION}\ncommand = \"{escaped}\"\nargs = []\n{env_vars}"
        ))
    });
    let Some(block) = block else {
        return AgentEdit::Error;
    };
    // A same-name table that is not ours stays, and a second header would
    // make the client reject the whole file.
    if !matches!(remove_legacy_mcp(config_path), Ok(OwnedEdit::Done)) {
        return AgentEdit::Error;
    }
    status(toml_edit::upsert_managed_block_path(
        config_path,
        MCP_BEGIN,
        MCP_END,
        &block,
    ))
}

fn remove_managed_mcp(config_path: &Path) -> AgentEdit {
    // #2228: only our table goes. Foreign tables found between the markers
    // stay (Codex Desktop appends below a block that ends the file).
    let section = format!("{CMM_SECTION}\n");
    if toml_edit::remove_managed_block_owned_path(
        config_path,
        MCP_BEGIN,
        MCP_END,
        &section,
    )
    .is_err()
    {
        return AgentEdit::Error;
    }
    status(remove_legacy_mcp(config_path))
}

/// `cbm_upsert_codex_mcp`. `env_vars` names the variables Codex forwards to
/// the server when they are set: both decide which daemon it talks to
/// (#1562, #1664).
pub fn upsert_codex_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_codex_mcp_path(binary_path, Path::new(config_path))
}

pub fn upsert_codex_mcp_path(
    binary_path: &str,
    config_path: &Path,
) -> AgentEdit {
    upsert_managed_mcp(
        binary_path,
        config_path,
        "env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]\n",
    )
}

/// `cbm_remove_codex_mcp`.
pub fn remove_codex_mcp(config_path: &str) -> AgentEdit {
    remove_managed_mcp(Path::new(config_path))
}

/// `cbm_remove_codex_mcp_owned`. The binary path is not consulted.
pub fn remove_codex_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_codex_mcp_owned_path(binary_path, Path::new(config_path))
}

pub fn remove_codex_mcp_owned_path(
    _binary_path: &str,
    config_path: &Path,
) -> AgentEdit {
    remove_managed_mcp(config_path)
}

/// `cbm_upsert_grok_mcp`. Grok passes its whole environment to the server,
/// so nothing is forwarded by name.
pub fn upsert_grok_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_grok_mcp_path(binary_path, Path::new(config_path))
}

pub fn upsert_grok_mcp_path(binary_path: &str, config_path: &Path) -> AgentEdit {
    upsert_managed_mcp(binary_path, config_path, "")
}

/// `cbm_remove_grok_mcp_owned`. The binary path is not consulted.
pub fn remove_grok_mcp_owned(binary_path: &str, config_path: &str) -> AgentEdit {
    remove_grok_mcp_owned_path(binary_path, Path::new(config_path))
}

pub fn remove_grok_mcp_owned_path(
    _binary_path: &str,
    config_path: &Path,
) -> AgentEdit {
    remove_managed_mcp(config_path)
}

fn vibe_mcp_body(binary_path: &str) -> Option<String> {
    fits(format!(
        "name = \"codebase-memory-mcp\"\ntransport = \"stdio\"\n\
         command = \"{}\"\nargs = []\n",
        escaped(binary_path)?
    ))
}

/// `cbm_upsert_vibe_mcp`: Mistral Vibe's `[[mcp_servers]]` array table. A
/// same-name table with another body is left alone and is an error.
pub fn upsert_vibe_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_vibe_mcp_path(binary_path, Path::new(config_path))
}

pub fn upsert_vibe_mcp_path(binary_path: &str, config_path: &Path) -> AgentEdit {
    let Some(body) = vibe_mcp_body(binary_path) else {
        return AgentEdit::Error;
    };
    match toml_edit::upsert_owned_named_array_table_path(
        config_path,
        "mcp_servers",
        "name",
        "codebase-memory-mcp",
        &body,
    ) {
        Ok(OwnedEdit::Done) => AgentEdit::Ok,
        Ok(OwnedEdit::Foreign) | Err(_) => AgentEdit::Error,
    }
}

/// `cbm_remove_vibe_mcp_owned`: `Foreign` when a same-name table with
/// another body is left in place.
pub fn remove_vibe_mcp_owned(binary_path: &str, config_path: &str) -> AgentEdit {
    remove_vibe_mcp_owned_path(binary_path, Path::new(config_path))
}

pub fn remove_vibe_mcp_owned_path(
    binary_path: &str,
    config_path: &Path,
) -> AgentEdit {
    let Some(body) = vibe_mcp_body(binary_path) else {
        return AgentEdit::Error;
    };
    match toml_edit::remove_owned_named_array_table_path(
        config_path,
        "mcp_servers",
        "name",
        "codebase-memory-mcp",
        &body,
    ) {
        Ok(OwnedEdit::Done) => AgentEdit::Ok,
        Ok(OwnedEdit::Foreign) => AgentEdit::Foreign,
        Err(_) => AgentEdit::Error,
    }
}

/// `cbm_toml_codex_hook_action_t`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexHookAction {
    Upsert,
    Remove,
}

/// `cbm_toml_codex_hook_failure_name`: the name used in install reports.
/// `None` is `none`.
pub fn codex_hook_failure_name(
    failure: Option<CodexHookFailure>,
) -> &'static str {
    toml_edit::codex_hook_failure_name(failure)
}

/// `cbm_reconcile_codex_hooks_command_detailed`: install or remove the
/// Codex lifecycle hooks that run `command` (`command_windows` on Windows).
/// `Ok` tells whether the block holds a PreToolUse hook. With `check_only`
/// the file is not written.
pub fn reconcile_codex_hooks_command_detailed(
    config_path: &str,
    command: &str,
    command_windows: &str,
    action: CodexHookAction,
    check_only: bool,
) -> Result<bool, CodexHookFailure> {
    reconcile_codex_hooks_command_detailed_path(
        Path::new(config_path),
        command,
        command_windows,
        action,
        check_only,
    )
}

pub fn reconcile_codex_hooks_command_detailed_path(
    config_path: &Path,
    command: &str,
    command_windows: &str,
    action: CodexHookAction,
    check_only: bool,
) -> Result<bool, CodexHookFailure> {
    toml_edit::reconcile_codex_hooks_path(
        config_path,
        CODEX_HOOK_BEGIN,
        CODEX_HOOK_END,
        command,
        command_windows,
        action == CodexHookAction::Upsert,
        check_only,
    )
}

/// `cbm_reconcile_codex_hooks_command`.
pub fn reconcile_codex_hooks_command(
    config_path: &str,
    command: &str,
    command_windows: &str,
    action: CodexHookAction,
    check_only: bool,
) -> AgentEdit {
    reconcile_codex_hooks_command_path(
        Path::new(config_path),
        command,
        command_windows,
        action,
        check_only,
    )
}

pub fn reconcile_codex_hooks_command_path(
    config_path: &Path,
    command: &str,
    command_windows: &str,
    action: CodexHookAction,
    check_only: bool,
) -> AgentEdit {
    status(reconcile_codex_hooks_command_detailed_path(
        config_path,
        command,
        command_windows,
        action,
        check_only,
    ))
}

/// `cbm_upsert_codex_hooks_command`.
pub fn upsert_codex_hooks_command(
    config_path: &str,
    command: &str,
    command_windows: &str,
) -> AgentEdit {
    reconcile_codex_hooks_command(
        config_path,
        command,
        command_windows,
        CodexHookAction::Upsert,
        false,
    )
}

/// `cbm_upsert_codex_hooks`: the hooks with the bare command name, for
/// config-level tests and manual callers.
pub fn upsert_codex_hooks(config_path: &str) -> AgentEdit {
    upsert_codex_hooks_command(
        config_path,
        BARE_AUGMENT_COMMAND,
        BARE_AUGMENT_COMMAND,
    )
}

/// `cbm_remove_codex_hooks`.
pub fn remove_codex_hooks(config_path: &str) -> AgentEdit {
    reconcile_codex_hooks_command(
        config_path,
        BARE_AUGMENT_COMMAND,
        BARE_AUGMENT_COMMAND,
        CodexHookAction::Remove,
        false,
    )
}

#[cfg(test)]
#[path = "toml_mcp_test.rs"]
mod tests;
