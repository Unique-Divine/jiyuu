//! Hook installation and removal for agent clients.
//!
//! Port of `cli.c` 4993-7108. Every function takes the paths it edits, so
//! callers decide where a client keeps its settings. Nothing here reads the
//! environment: `ClaudeContext` carries the two values the C read from
//! process state.

// A build without the C program compiles out the install engine, the only
// caller of much of this module, so dead code is checked in builds with
// feature `native-engine-abi` only.
#![cfg_attr(
    not(feature = "native-engine-abi"),
    allow(dead_code, unused_imports)
)]

mod claude;
mod clients;
mod command;
mod json;
pub(crate) mod node;
mod quote;
mod scripts;
#[cfg(test)]
mod test_support;

pub use claude::*;
pub use clients::*;
pub use command::*;
pub use quote::{powershell_quote_word, shell_quote_word};
pub use scripts::*;

/// The C `CLI_ERR`. Hook edits report no further detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookError;

pub type HookResult<T = ()> = Result<T, HookError>;

/// Whether an edit found Mori's own content or someone else's at the target.
/// `Foreign` is the C status 1: nothing was changed and it is not an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ownership {
    Owned,
    Foreign,
}

/// Process state the Claude Code hooks depended on in C.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClaudeContext<'a> {
    /// `$CLAUDE_CONFIG_DIR`. `None` or empty means unset.
    pub config_dir: Option<&'a std::ffi::OsStr>,
    /// The C `g_previous_managed_mcp_command`: the binary a coordinated
    /// activation is replacing, whose exec-form hooks are removed on upsert.
    pub previous_binary: Option<&'a str>,
}

/// C buffer sizes. A string must be shorter than its buffer or the C failed.
pub(crate) const BUF_1K: usize = 1024;
pub(crate) const BUF_8K: usize = 8192;

/// `snprintf` into a buffer of `size` bytes: empty and overlong results fail.
pub(crate) fn fit(text: String, size: usize) -> HookResult<String> {
    if text.is_empty() || text.len() >= size {
        return Err(HookError);
    }
    Ok(text)
}
