//! Managed instruction blocks in agent instruction files.

use super::AgentEdit;

pub const CMM_MARKER_START: &str = "<!-- codebase-memory-mcp:start -->";
pub const CMM_MARKER_END: &str = "<!-- codebase-memory-mcp:end -->";
pub const WINDSURF_GLOBAL_RULES_MAX_BYTES: usize = 6000;

/// `read_file_str`: the file's bytes, or `None` when it cannot be opened or
/// is larger than 10 MB.
pub fn read_file_str(path: &str) -> Option<Vec<u8>> {
    let _ = path;
    todo!()
}

/// `ensure_parent_dir`.
pub fn ensure_parent_dir(path: &str) -> AgentEdit {
    let _ = path;
    todo!()
}

/// `cbm_upsert_instructions`.
pub fn upsert_instructions(path: &str, content: &str) -> AgentEdit {
    let _ = (path, content);
    todo!()
}

/// `cbm_upsert_windsurf_rules`: the same block, refused when the file would
/// exceed Windsurf's 6000-byte limit for global rules.
pub fn upsert_windsurf_rules(path: &str, content: &str) -> AgentEdit {
    let _ = (path, content);
    todo!()
}

/// `cbm_remove_instructions`.
pub fn remove_instructions(path: &str) -> AgentEdit {
    let _ = path;
    todo!()
}
