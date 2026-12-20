//! Hook scripts Mori owns on disk: the Claude Code gate, session and
//! subagent scripts, the Augment adapters and the Cline adapters.

use super::{ClaudeContext, HookResult, Ownership};

/// The three Claude Code hook scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeScript {
    Gate,
    Session,
    Subagent,
}

impl ClaudeScript {
    /// The file name on this platform. Windows installs `.cmd` scripts.
    pub const fn name(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Self::Gate, false) => "cbm-code-discovery-gate",
            (Self::Gate, true) => "cbm-code-discovery-gate.cmd",
            (Self::Session, false) => "cbm-session-reminder",
            (Self::Session, true) => "cbm-session-reminder.cmd",
            (Self::Subagent, false) => "cbm-subagent-reminder",
            (Self::Subagent, true) => "cbm-subagent-reminder.cmd",
        }
    }

    /// The extensionless name every platform used before the `.cmd` scripts.
    pub const fn legacy_name(self) -> &'static str {
        match self {
            Self::Gate => "cbm-code-discovery-gate",
            Self::Session => "cbm-session-reminder",
            Self::Subagent => "cbm-subagent-reminder",
        }
    }
}

pub const AUGMENT_SESSION_SCRIPT: &str = if cfg!(windows) {
    "codebase-memory-session.ps1"
} else {
    "codebase-memory-session.sh"
};
pub const AUGMENT_COVERAGE_SCRIPT: &str = if cfg!(windows) {
    "codebase-memory-coverage.ps1"
} else {
    "codebase-memory-coverage.sh"
};

/// The Cline events that get a context adapter script.
pub const CLINE_CONTEXT_EVENTS: [&str; 4] =
    ["TaskStart", "TaskResume", "UserPromptSubmit", "PreCompact"];

/// The session script released before the scripts delegated to the binary.
pub const RELEASED_SESSION_SCRIPT: &str = "";
/// The subagent script released before the scripts delegated to the binary.
pub const RELEASED_SUBAGENT_SCRIPT: &str = "";

/// The text of a Claude Code hook script for this platform.
pub fn build_current_hook_script(
    script: ClaudeScript,
    binary_path: &str,
) -> HookResult<String> {
    todo!()
}

/// The gate script released with a double-quoted binary path.
pub fn build_released_gate_script(binary_path: &str) -> HookResult<String> {
    todo!()
}

/// The released texts that still count as ours for one script.
pub fn released_hook_scripts(
    script: ClaudeScript,
    binary_path: &str,
) -> Vec<String> {
    todo!()
}

/// Write `script` at `path` with mode 0755 when the file is absent, equal
/// to `script`, or equal to one of `legacy`. Anything else is left alone
/// and reported as false.
pub fn write_owned_hook_script(
    path: &str,
    script: &str,
    legacy: &[&str],
) -> bool {
    todo!()
}

/// Delete `path` when its bytes are `current` or one of `released`.
pub fn remove_owned_hook_script(
    path: &str,
    current: &str,
    released: &[&str],
) -> HookResult<Ownership> {
    todo!()
}

/// Windows cleanup of the extensionless twin of a `.cmd` script. A foreign
/// file is kept and is not an error.
pub fn remove_owned_legacy_hook_script(
    hooks_dir: &str,
    legacy_name: &str,
    current_script: &str,
    released: &[&str],
) -> HookResult {
    todo!()
}

/// Install one Claude Code hook script under `<config dir>/hooks`.
pub fn install_claude_hook_script(
    context: &ClaudeContext<'_>,
    script: ClaudeScript,
    home: &str,
    binary_path: &str,
) -> bool {
    todo!()
}

/// Dry-run check: would `install_claude_hook_script` accept the file that
/// is on disk now. Reads only.
pub fn hook_script_write_would_succeed(
    context: &ClaudeContext<'_>,
    home: &str,
    binary_path: &str,
    script_name: &str,
) -> bool {
    todo!()
}

pub fn build_augment_session_script(binary_path: &str) -> HookResult<String> {
    todo!()
}

pub fn install_augment_session_script(
    binary_path: &str,
    script_path: &str,
) -> bool {
    todo!()
}

pub fn build_augment_coverage_script(binary_path: &str) -> HookResult<String> {
    todo!()
}

pub fn install_augment_coverage_script(
    binary_path: &str,
    script_path: &str,
) -> bool {
    todo!()
}

/// `<cline root>/hooks/<event>`, with `.ps1` on Windows.
pub fn cline_hook_path(cline_root: &str, event: &str) -> HookResult<String> {
    todo!()
}

pub fn build_cline_context_script(
    binary_path: &str,
    event: &str,
) -> HookResult<String> {
    todo!()
}
