//! Claude Code hooks: pre-tool search, post-tool read, session, subagent.

use super::{ClaudeContext, HookResult};

/// The PreToolUse matcher for search augmentation.
pub const HOOK_SEARCH_MATCHER: &str = "Grep|Glob|Bash";
/// The PostToolUse matcher: reads, and the graph tools that reset the
/// drift reminder's search count.
pub const HOOK_READ_MATCHER: &str = "Read|mcp__.*codebase-memory-mcp__.*";
/// The backstop written to settings. The binary bounds itself well below.
pub const HOOK_TIMEOUT_SEC: i32 = 5;
/// The arguments of an exec-form Claude hook: `<binary> hook-augment`.
pub const CLAUDE_EXEC_ARGS: &[&str] = &["hook-augment"];

/// Write the PreToolUse and PostToolUse hooks. With a binary path the hook
/// runs the binary directly, otherwise the gate script.
pub fn upsert_claude_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    todo!()
}

pub fn remove_claude_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    todo!()
}

/// Write the four SessionStart hooks (startup, resume, clear, compact).
pub fn upsert_session_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    todo!()
}

pub fn remove_session_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    todo!()
}

/// Write the SubagentStart hook with matcher `*`.
pub fn upsert_claude_subagent_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    todo!()
}

pub fn remove_claude_subagent_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    todo!()
}

/// Whether `<config dir>/settings.json` holds all four current SessionStart
/// hooks with the expected command, arguments and timeout.
pub fn has_complete_claude_session_hooks(
    context: &ClaudeContext<'_>,
    home: &str,
    binary_path: Option<&str>,
) -> bool {
    todo!()
}
