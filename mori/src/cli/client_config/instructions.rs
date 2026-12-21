//! Managed instruction blocks in agent instruction files.

use crate::config_text_edit::{self as text_edit, Markers};

use super::skills::{DIR_PERMS, mkdirp};
use super::{AgentEdit, CLI_BUF_1K, status};

pub const CMM_MARKER_START: &str = "<!-- codebase-memory-mcp:start -->";
pub const CMM_MARKER_END: &str = "<!-- codebase-memory-mcp:end -->";
pub const WINDSURF_GLOBAL_RULES_MAX_BYTES: usize = 6000;

/// `ensure_parent_dir`: create the directory that holds `path`.
pub fn ensure_parent_dir(path: &str) -> AgentEdit {
    if path.is_empty() || path.len() >= CLI_BUF_1K {
        return AgentEdit::Error;
    }
    match path.rfind(['/', '\\']) {
        None | Some(0) => AgentEdit::Ok,
        Some(separator) if mkdirp(&path[..separator], DIR_PERMS) => {
            AgentEdit::Ok
        }
        Some(_) => AgentEdit::Error,
    }
}

fn upsert_block(path: &str, content: &str, limit: usize) -> AgentEdit {
    if ensure_parent_dir(path) != AgentEdit::Ok {
        return AgentEdit::Error;
    }
    status(text_edit::config_path(path.as_bytes()).and_then(|path| {
        text_edit::upsert(
            path,
            Markers::new(
                CMM_MARKER_START.as_bytes(),
                CMM_MARKER_END.as_bytes(),
            )?,
            content.as_bytes(),
            limit,
        )
    }))
}

/// `cbm_upsert_instructions`: write `content` between the marker comments,
/// replacing an earlier block and keeping the rest of the file.
pub fn upsert_instructions(path: &str, content: &str) -> AgentEdit {
    upsert_block(path, content, text_edit::MAX_BYTES)
}

/// `cbm_upsert_windsurf_rules`: the same block, refused when the file would
/// exceed Windsurf's 6000-byte limit for global rules.
pub fn upsert_windsurf_rules(path: &str, content: &str) -> AgentEdit {
    upsert_block(path, content, WINDSURF_GLOBAL_RULES_MAX_BYTES)
}

/// `cbm_remove_instructions`: remove the marked block.
pub fn remove_instructions(path: &str) -> AgentEdit {
    status(text_edit::config_path(path.as_bytes()).and_then(|path| {
        text_edit::remove_block(
            path,
            Markers::new(
                CMM_MARKER_START.as_bytes(),
                CMM_MARKER_END.as_bytes(),
            )?,
        )
    }))
}

#[cfg(test)]
#[path = "instructions_test.rs"]
mod tests;
