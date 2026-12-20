//! MCP entries and Codex hooks in TOML client configs.

use super::AgentEdit;

/// `cbm_toml_codex_hook_action_t`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexHookAction {
    Upsert,
    Remove,
}

/// `cbm_toml_codex_hook_failure_t`, without the `NONE` value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum CodexHookFailure {
    InvalidArgument = 1,
    CommandRender,
    ConfigRead,
    UnsafeContent,
    MalformedConfig,
    AmbiguousOwnership,
    ConflictingHooks,
    EditBuild,
    ConfigWrite,
}

/// `cbm_toml_codex_hook_failure_name`.
pub fn codex_hook_failure_name(
    failure: Option<CodexHookFailure>,
) -> &'static str {
    let _ = failure;
    todo!()
}

/// `cbm_reconcile_codex_hooks_command_detailed`. `Ok` carries whether the
/// block holds a PreToolUse hook (`pretool_written`).
pub fn reconcile_codex_hooks_command_detailed(
    config_path: &str,
    command: &str,
    command_windows: &str,
    action: CodexHookAction,
    check_only: bool,
) -> Result<bool, CodexHookFailure> {
    let _ = (config_path, command, command_windows, action, check_only);
    todo!()
}

/// `cbm_reconcile_codex_hooks_command`.
pub fn reconcile_codex_hooks_command(
    config_path: &str,
    command: &str,
    command_windows: &str,
    action: CodexHookAction,
    check_only: bool,
) -> AgentEdit {
    let _ = (config_path, command, command_windows, action, check_only);
    todo!()
}

macro_rules! todo_fns {
    ($($(#[$meta:meta])* $name:ident($($arg:ident),*);)*) => {$(
        $(#[$meta])*
        pub fn $name($($arg: &str),*) -> AgentEdit {
            let _ = ($($arg),*);
            todo!()
        }
    )*};
}

todo_fns! {
    upsert_codex_mcp(binary_path, config_path);
    remove_codex_mcp(config_path);
    remove_codex_mcp_owned(binary_path, config_path);
    upsert_codex_hooks_command(config_path, command, command_windows);
    upsert_codex_hooks(config_path);
    remove_codex_hooks(config_path);
    upsert_vibe_mcp(binary_path, config_path);
    /// `Foreign` when a same-name table with another body is left in place.
    remove_vibe_mcp_owned(binary_path, config_path);
    upsert_grok_mcp(binary_path, config_path);
    remove_grok_mcp_owned(binary_path, config_path);
}
