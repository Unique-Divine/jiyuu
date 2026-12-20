//! MCP entries, instructions and skills written into agent client configs.
//!
//! Port of `cli.c` 1598-3034 and 3699-4992. Every editing function returns
//! `AgentEdit`, the C integer result: `Ok` is `CLI_OK`, `Error` is `CLI_ERR`,
//! and `Foreign` is the editors' "left a foreign entry alone" code.

// Removed when the entry switches to Rust.
#![allow(dead_code, unused_imports)]

mod hook_commands;
mod instructions;
mod json_mcp;
mod skills;
mod text;
mod toml_mcp;
mod yaml_mcp;

#[cfg(all(test, unix, not(feature = "native-engine-abi")))]
mod test_shims;

pub use crate::clients::AgentEdit;
pub use hook_commands::*;
pub use instructions::*;
pub use json_mcp::*;
pub use skills::*;
pub use text::*;
pub use toml_mcp::*;
pub use yaml_mcp::*;

/// An MCP install or removal as the install engine calls it:
/// `(binary_path, config_path)`.
pub type McpEditFn = fn(&str, &str) -> AgentEdit;
