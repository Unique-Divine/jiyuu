//! MCP entries in YAML client configs (Hermes and goose).

use std::path::Path;

use crate::config_yaml_edit::{self as yaml_edit, OwnedEdit};

use super::{AgentEdit, CLI_BUF_8K};

const ENTRY_KEY: &str = "codebase-memory-mcp";

/// `cbm_build_yaml_stdio_mcp_block`: the indented body of our entry, or
/// `None` when the path cannot be a YAML scalar or the block exceeds the C
/// 8 KiB buffer. A client parses these bytes, so they are a contract: goose
/// drops an entry without `name` and reports nothing (#1675).
pub fn build_yaml_stdio_mcp_block(
    binary_path: &str,
    goose_schema: bool,
) -> Option<String> {
    let encoded = String::from_utf8(
        yaml_edit::encode_double_quoted_scalar(binary_path.as_bytes()).ok()?,
    )
    .ok()?;
    let block = if goose_schema {
        format!(
            "    name: codebase-memory-mcp\n    type: stdio\n    cmd: {encoded}\n    \
             args: []\n    enabled: true\n"
        )
    } else {
        format!("    command: {encoded}\n")
    };
    (block.len() < CLI_BUF_8K).then_some(block)
}

fn edit(
    binary_path: &str,
    config_path: &Path,
    section_key: &str,
    goose_schema: bool,
    remove: bool,
) -> Option<OwnedEdit> {
    let block = build_yaml_stdio_mcp_block(binary_path, goose_schema)?;
    let file =
        std::ffi::CString::new(config_path.as_os_str().as_encoded_bytes())
            .ok()?;
    if remove {
        yaml_edit::remove_owned_mapping_entry(
            &file,
            section_key,
            ENTRY_KEY,
            &block,
        )
    } else {
        yaml_edit::upsert_owned_mapping_entry(
            &file,
            section_key,
            ENTRY_KEY,
            &block,
        )
    }
    .ok()
}

// A same-name entry with other content is left alone and is an error.
fn upsert(
    binary_path: &str,
    config_path: &Path,
    section_key: &str,
    goose_schema: bool,
) -> AgentEdit {
    match edit(binary_path, config_path, section_key, goose_schema, false) {
        Some(OwnedEdit::Done) => AgentEdit::Ok,
        Some(OwnedEdit::Foreign) | None => AgentEdit::Error,
    }
}

fn remove(
    binary_path: &str,
    config_path: &Path,
    section_key: &str,
    goose_schema: bool,
) -> AgentEdit {
    match edit(binary_path, config_path, section_key, goose_schema, true) {
        Some(OwnedEdit::Done) => AgentEdit::Ok,
        Some(OwnedEdit::Foreign) => AgentEdit::Foreign,
        None => AgentEdit::Error,
    }
}

/// `cbm_upsert_hermes_mcp`: `mcp_servers.codebase-memory-mcp.command`.
#[cfg(test)]
pub fn upsert_hermes_mcp(binary_path: &str, config_path: &str) -> AgentEdit {
    upsert_hermes_mcp_path(binary_path, Path::new(config_path))
}

pub fn upsert_hermes_mcp_path(
    binary_path: &str,
    config_path: &Path,
) -> AgentEdit {
    upsert(binary_path, config_path, "mcp_servers", false)
}

/// `cbm_remove_hermes_mcp_owned`: `Foreign` when a modified entry is left in
/// place.
#[cfg(test)]
pub fn remove_hermes_mcp_owned(
    binary_path: &str,
    config_path: &str,
) -> AgentEdit {
    remove_hermes_mcp_owned_path(binary_path, Path::new(config_path))
}

pub fn remove_hermes_mcp_owned_path(
    binary_path: &str,
    config_path: &Path,
) -> AgentEdit {
    remove(binary_path, config_path, "mcp_servers", false)
}

/// `cbm_upsert_goose_mcp`: `extensions.codebase-memory-mcp`.
pub fn upsert_goose_mcp(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    upsert(binary_path, Path::new(config_path), "extensions", true)
}

/// `cbm_remove_goose_mcp_owned`: `Foreign` when a modified entry is left in
/// place.
pub fn remove_goose_mcp_owned(
    binary_path: &str,
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> AgentEdit {
    remove(binary_path, Path::new(config_path), "extensions", true)
}

#[cfg(test)]
#[path = "yaml_mcp_test.rs"]
mod tests;
