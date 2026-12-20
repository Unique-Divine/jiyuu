//! Hook installation and removal for agent clients.
//!
//! Port of `cli.c` 4993-7108. Every function takes the paths it edits, so
//! callers decide where a client keeps its settings. Nothing here reads the
//! environment: `ClaudeContext` carries the two values the C read from
//! process state.

// Removed when the entry switches to Rust.
#![allow(dead_code, unused_imports)]
// Dropped as the bodies land.
#![allow(unused_variables, unreachable_code, clippy::diverging_sub_expression)]

mod claude;
mod clients;
mod command;
mod json;
mod quote;
mod scripts;

pub use claude::*;
pub use clients::*;
pub use command::*;
pub use json::{HookRemove, HookUpsert, remove_hooks_json, upsert_hooks_json};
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
    pub config_dir: Option<&'a str>,
    /// The C `g_previous_managed_mcp_command`: the binary a coordinated
    /// activation is replacing, whose exec-form hooks are removed on upsert.
    pub previous_binary: Option<&'a str>,
}

/// C buffer sizes. A string must be shorter than its buffer or the C failed.
pub(crate) const BUF_1K: usize = 1024;
pub(crate) const BUF_8K: usize = 8192;
pub(crate) const BUF_32: usize = 32;

/// `snprintf` into a buffer of `size` bytes: empty and overlong results fail.
pub(crate) fn fit(text: String, size: usize) -> HookResult<String> {
    if text.is_empty() || text.len() >= size {
        return Err(HookError);
    }
    Ok(text)
}
