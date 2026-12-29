//! The `mori-graph` MCP entries `mori install` writes for Claude Code and
//! Codex. Their name and markers differ from what older installs wrote, so
//! both can sit in one file until `mori uninstall` removes the old one.

use crate::client_config::{AgentEdit, JsonMcpSchema, upsert_json_named_mcp};
use crate::config_toml_edit::{escape_basic_string, upsert_managed_block_path};

/// `CBM_MCP_SERVER_KEY`.
const SERVER_KEY: &str = "mori-graph";
const BUF_8K: usize = 8192;

/// `cbm_install_mori_claude_mcp`.
pub(super) fn install_claude(
    binary_path: &str,
    config_path: impl AsRef<std::path::Path>,
    argument: Option<&str>,
) -> AgentEdit {
    upsert_json_named_mcp(
        binary_path,
        config_path.as_ref(),
        &["mcpServers"],
        JsonMcpSchema::Standard,
        SERVER_KEY,
        argument,
    )
}

/// `cbm_install_mori_codex_mcp`.
pub(super) fn install_codex(
    binary_path: &str,
    config_path: impl AsRef<std::path::Path>,
    argument: Option<&str>,
) -> AgentEdit {
    let Ok(escaped) = escape_basic_string(binary_path, BUF_8K) else {
        return AgentEdit::Error;
    };
    let args = match argument {
        Some(arg) => {
            let Ok(value) = escape_basic_string(arg, BUF_8K) else {
                return AgentEdit::Error;
            };
            format!("\"{value}\"")
        }
        None => String::new(),
    };
    // Codex forwards only the listed variables to stdio servers. Both decide
    // which cache and daemon the server talks to.
    let block = format!(
        "[mcp_servers.{SERVER_KEY}]\ncommand = \"{escaped}\"\nargs = [{args}]\n\
         env_vars = [\"CBM_CACHE_DIR\", \"CBM_RUNTIME_DIR\"]\n"
    );
    if block.len() >= BUF_8K {
        return AgentEdit::Error;
    }
    match upsert_managed_block_path(
        config_path.as_ref(),
        &format!("# >>> {SERVER_KEY} MCP >>>"),
        &format!("# <<< {SERVER_KEY} MCP <<<"),
        &block,
    ) {
        Ok(()) => AgentEdit::Ok,
        Err(_) => AgentEdit::Error,
    }
}

#[cfg(test)]
#[path = "mori_mcp_test.rs"]
mod tests;
