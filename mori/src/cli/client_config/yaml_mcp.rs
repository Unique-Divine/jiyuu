//! MCP entries in YAML client configs (Hermes and goose).

use super::AgentEdit;

/// `cbm_build_yaml_stdio_mcp_block`: the indented entry body, or `None` when
/// the path cannot be encoded or the block exceeds 8 KiB.
pub fn build_yaml_stdio_mcp_block(
    binary_path: &str,
    goose_schema: bool,
) -> Option<String> {
    let _ = (binary_path, goose_schema);
    todo!()
}

pub fn upsert_hermes_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    let _ = (binary_path, config_path);
    todo!()
}

/// `Foreign` when a modified entry is left in place.
pub fn remove_hermes_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    let _ = (binary_path, config_path);
    todo!()
}

pub fn upsert_goose_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    let _ = (binary_path, config_path);
    todo!()
}

/// `Foreign` when a modified entry is left in place.
pub fn remove_goose_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    let _ = (binary_path, config_path);
    todo!()
}
