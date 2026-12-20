//! Hook command lines shared by the hook installers, and the Copilot hook
//! manifest. `None` is `CLI_ERR`: a path that cannot be quoted or a command
//! longer than the C 8 KiB buffers.

use super::AgentEdit;

/// `cbm_build_augment_command`: `'<binary>' hook-augment`.
pub fn build_augment_command(binary_path: &str) -> Option<String> {
    let _ = binary_path;
    todo!()
}

/// `cbm_build_augment_dialect_command`: adds `--dialect <dialect>` for a
/// known dialect.
pub fn build_augment_dialect_command(
    binary_path: &str,
    dialect: &str,
) -> Option<String> {
    let _ = (binary_path, dialect);
    todo!()
}

/// `cbm_build_augment_command_windows`: `& '<binary>' hook-augment`.
pub fn build_augment_command_windows(binary_path: &str) -> Option<String> {
    let _ = binary_path;
    todo!()
}

/// A hook command and the shell a client must run it in. `shell` is empty
/// off Windows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DialectHookCommand {
    pub command: String,
    pub shell: &'static str,
}

/// `cbm_build_dialect_hook_command`.
pub fn build_dialect_hook_command(
    binary_path: &str,
    dialect: &str,
    windows: bool,
) -> Option<DialectHookCommand> {
    let _ = (binary_path, dialect, windows);
    todo!()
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

/// `cbm_optional_hook_supported`.
pub fn optional_hook_supported(agent_name: Option<&str>, windows: bool) -> bool {
    let _ = (agent_name, windows);
    todo!()
}

/// `cbm_current_platform_is_windows`.
pub fn current_platform_is_windows() -> bool {
    cfg!(windows)
}

/// `cbm_build_copilot_hook_command` for `SessionStart`, `SubagentStart` or
/// `PostToolUse`.
pub fn build_copilot_hook_command(
    binary_path: &str,
    event: &str,
    powershell: bool,
) -> Option<String> {
    let _ = (binary_path, event, powershell);
    todo!()
}

/// `cbm_build_copilot_hook_manifest`. Without `include_posttool` this is the
/// manifest that releases up to v0.12 wrote.
pub fn build_copilot_hook_manifest(
    binary_path: &str,
    include_posttool: bool,
) -> Option<String> {
    let _ = (binary_path, include_posttool);
    todo!()
}

/// `cbm_upsert_copilot_hooks`.
pub fn upsert_copilot_hooks(
    binary_path: &str,
    manifest_path: &str,
) -> AgentEdit {
    let _ = (binary_path, manifest_path);
    todo!()
}

/// `cbm_remove_copilot_hooks`.
pub fn remove_copilot_hooks(
    manifest_path: &str,
    binary_path: &str,
) -> AgentEdit {
    let _ = (manifest_path, binary_path);
    todo!()
}
