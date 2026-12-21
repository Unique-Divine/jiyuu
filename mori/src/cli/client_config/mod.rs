//! MCP entries, instructions and skills written into agent client configs.
//!
//! Port of `cli.c` 1598-3034 and 3699-4992. Every editing function returns
//! `AgentEdit`, the C integer result: `Ok` is `CLI_OK`, `Error` is `CLI_ERR`,
//! and `Foreign` is the editors' "left a foreign entry alone" code.

// A build without the C program compiles out the install engine, the only
// caller of much of this module, so dead code is checked in builds with
// feature `native-engine-abi` only.
#![cfg_attr(
    not(feature = "native-engine-abi"),
    allow(dead_code, unused_imports)
)]

mod hook_commands;
mod instructions;
mod json_mcp;
mod json_text;
mod skills;
mod text;
mod toml_mcp;
mod yaml_mcp;

#[cfg(all(test, not(feature = "native-engine-abi")))]
mod test_shims;
#[cfg(test)]
mod test_support;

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
pub type McpEditFn = fn(&str, &std::path::Path) -> AgentEdit;

const CLI_BUF_1K: usize = 1024;
const CLI_BUF_8K: usize = 8192;

/// A path for the editors that take C strings. A path with an interior NUL
/// cannot name a file.
fn c_path(
    path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> Option<std::ffi::CString> {
    std::ffi::CString::new(path.as_ref().as_encoded_bytes()).ok()
}

fn status<T, E>(result: Result<T, E>) -> AgentEdit {
    match result {
        Ok(_) => AgentEdit::Ok,
        Err(_) => AgentEdit::Error,
    }
}
