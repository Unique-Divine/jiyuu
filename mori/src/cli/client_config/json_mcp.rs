//! MCP server entries in JSON, JSONC and JSON5 client configs. Edits keep
//! the rest of the file byte for byte.

use super::AgentEdit;

pub const DEFAULT_MCP_SERVER_NAME: &str = "codebase-memory-mcp";
pub const ANALYSIS_MCP_SERVER_NAME: &str = "codebase-memory-analysis";
pub const SCOUT_MCP_SERVER_NAME: &str = "codebase-memory-scout";
pub const ANALYSIS_PROFILE_ARGUMENT: &str = "--tool-profile=analysis";
pub const SCOUT_PROFILE_ARGUMENT: &str = "--tool-profile=scout";

/// The entry shape a client expects (`cbm_json_mcp_schema_t`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JsonMcpSchema {
    Standard,
    OpenClaw,
    VsCode,
    LocalArray,
    Cline,
    Copilot,
    Factory,
    Crush,
}

/// The binary that started the current install or update, if it differs from
/// the one being installed (`g_previous_managed_mcp_command`).
pub fn previous_managed_mcp_command() -> Option<String> {
    todo!()
}

/// Run `operation` with `previous` as the previous managed binary on this
/// thread, then restore the earlier value.
pub fn with_previous_managed_mcp_command<T>(
    previous: Option<&str>,
    operation: impl FnOnce() -> T,
) -> T {
    let _ = previous;
    operation()
}

/// `cbm_mcp_command_path_probe_safe_for_testing`: whether a command read from
/// a config may be probed on disk.
pub fn mcp_command_path_probe_safe(command: &str, windows: bool) -> bool {
    let _ = (command, windows);
    todo!()
}

/// `cbm_upsert_json_named_mcp`.
pub fn upsert_json_named_mcp(
    binary_path: &str,
    config_path: &str,
    object_path: &[&str],
    schema: JsonMcpSchema,
    entry_name: &str,
    argument: Option<&str>,
) -> AgentEdit {
    let _ = (
        binary_path,
        config_path,
        object_path,
        schema,
        entry_name,
        argument,
    );
    todo!()
}

/// `cbm_remove_json_named_mcp`.
pub fn remove_json_named_mcp(
    config_path: &str,
    object_path: &[&str],
    schema: JsonMcpSchema,
    entry_name: &str,
    argument: Option<&str>,
    expected_binary: Option<&str>,
) -> AgentEdit {
    let _ = (
        config_path,
        object_path,
        schema,
        entry_name,
        argument,
        expected_binary,
    );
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
    /// Cursor, Gemini, OpenHands and Qwen: `mcpServers`.
    install_editor_mcp(binary_path, config_path);
    remove_editor_mcp(config_path);
    remove_editor_mcp_owned(binary_path, config_path);
    /// OpenClaw: `mcp.servers`.
    install_openclaw_mcp(binary_path, config_path);
    remove_openclaw_mcp(config_path);
    remove_openclaw_mcp_owned(binary_path, config_path);
    upsert_openclaw_compaction(config_path);
    remove_openclaw_compaction(config_path);
    /// OpenHands `settings.json`: `mcp_config`.
    upsert_openhands_settings_mcp(binary_path, settings_path);
    remove_openhands_settings_mcp(settings_path);
    /// VS Code: `servers` with `type: stdio`.
    install_vscode_mcp(binary_path, config_path);
    remove_vscode_mcp(config_path);
    remove_vscode_mcp_owned(binary_path, config_path);
    /// Zed: `context_servers`.
    install_zed_mcp(binary_path, config_path);
    remove_zed_mcp(config_path);
    remove_zed_mcp_owned(binary_path, config_path);
    /// OpenCode: `mcp` with a command array.
    upsert_opencode_mcp(binary_path, config_path);
    remove_opencode_mcp(config_path);
    remove_opencode_mcp_owned(binary_path, config_path);
    upsert_kilo_mcp(binary_path, config_path);
    remove_kilo_mcp_owned(binary_path, config_path);
    upsert_cline_mcp(binary_path, config_path);
    remove_cline_mcp_owned(binary_path, config_path);
    upsert_copilot_mcp(binary_path, config_path);
    remove_copilot_mcp_owned(binary_path, config_path);
    upsert_factory_mcp(binary_path, config_path);
    remove_factory_mcp_owned(binary_path, config_path);
    upsert_crush_mcp(binary_path, config_path);
    remove_crush_mcp_owned(binary_path, config_path);
    upsert_crush_context_path(config_path, context_path);
    remove_crush_context_path(config_path, context_path);
    upsert_antigravity_mcp(binary_path, config_path);
    remove_antigravity_mcp(config_path);
    remove_antigravity_mcp_owned(binary_path, config_path);
    /// Junie: the default, scout and analysis servers under `mcpServers`.
    upsert_junie_mcp(binary_path, config_path);
    remove_junie_mcp(config_path);
    remove_junie_mcp_owned(binary_path, config_path);
}
