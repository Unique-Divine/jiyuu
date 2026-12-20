//! Hook command strings written into client settings.
//!
//! `cli.c` defines these outside the hook range (3418-3520 and 4338-4425).
//! They are ported here because every hook below is identified by the exact
//! command bytes they produce.

use super::{ClaudeContext, HookResult};

/// `'<binary>' hook-augment`.
pub fn build_augment_command(binary_path: &str) -> HookResult<String> {
    todo!()
}

/// `'<binary>' hook-augment --dialect <dialect>` for a known dialect.
pub fn build_augment_dialect_command(
    binary_path: &str,
    dialect: &str,
) -> HookResult<String> {
    todo!()
}

/// `& '<binary>' hook-augment` for PowerShell.
pub fn build_augment_command_windows(binary_path: &str) -> HookResult<String> {
    todo!()
}

/// A dialect hook command and the shell selector that goes with it. The
/// shell is empty on POSIX and `powershell` on Windows.
pub struct DialectCommand {
    pub command: String,
    pub shell: String,
}

pub fn build_qwen_hook_command(
    binary_path: &str,
    windows: bool,
) -> HookResult<DialectCommand> {
    todo!()
}

pub fn build_qoder_hook_command(
    binary_path: &str,
    windows: bool,
) -> HookResult<DialectCommand> {
    todo!()
}

/// The command Claude Code runs for one hook script under its config dir.
pub fn build_claude_hook_command(
    script_name: &str,
    config_dir: Option<&str>,
    windows: bool,
) -> HookResult<String> {
    todo!()
}

/// `build_claude_hook_command` for the platform this binary runs on.
pub fn resolve_hook_command(
    context: &ClaudeContext<'_>,
    script_name: &str,
) -> HookResult<String> {
    todo!()
}

/// The shell-quoted form shipped before the Windows `cmd.exe` wrapper.
pub fn resolve_previous_hook_command(
    context: &ClaudeContext<'_>,
    script_name: &str,
) -> HookResult<String> {
    todo!()
}

/// The unquoted form shipped before hook paths were shell quoted.
pub fn resolve_released_hook_command(
    context: &ClaudeContext<'_>,
    script_name: &str,
) -> HookResult<String> {
    todo!()
}

/// `$CLAUDE_CONFIG_DIR`, else `<home>/.claude`, else empty.
pub fn claude_config_dir(context: &ClaudeContext<'_>, home: &str) -> String {
    todo!()
}
