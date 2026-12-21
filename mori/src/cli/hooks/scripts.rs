//! Hook scripts Mori owns on disk: the Claude Code gate, session and
//! subagent scripts, the Augment adapters and the Cline adapters.
//!
//! A script is ours only while its bytes equal a text an installer wrote.
//! The builders here produce those texts. A modified file is left alone.

use super::quote::{
    escape_batch_value, powershell_quote_word, shell_quote_word,
};
use super::{BUF_1K, BUF_8K, HookError, HookResult, fit};

#[path = "scripts_file.rs"]
mod file;
pub use file::*;

/// The three Claude Code hook scripts.
///
/// The gate keeps its legacy file name so existing settings entries and
/// uninstall keep working. Despite the name it never blocks a tool call:
/// a missing, old or hung binary ends in a silent exit 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeScript {
    Gate,
    Session,
    Subagent,
}

impl ClaudeScript {
    pub const ALL: [Self; 3] = [Self::Gate, Self::Session, Self::Subagent];

    /// The file name on this platform. Windows installs `.cmd` scripts:
    /// extensionless bash shims there open the "How do you want to open
    /// this file?" dialog when an editor scans the hooks directory.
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

    /// The script whose file name on this platform is `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|script| script.name() == name)
    }

    const fn posix_prefix(self) -> &'static str {
        match self {
            Self::Gate => concat!(
                "#!/usr/bin/env bash\n",
                "# codebase-memory-mcp search augmenter (Claude Code PreToolUse).\n",
                "# NOTE: the legacy filename is kept for zero-migration upgrades.\n",
                "# Despite the name this NEVER blocks a tool call - it only adds\n",
                "# graph context. Any failure is silent (exit 0, no output).\n",
                "BIN=",
            ),
            Self::Session => concat!(
                "#!/usr/bin/env bash\n",
                "# SessionStart context adapter installed by codebase-memory-mcp.\n",
                "# Fail-open: it never blocks or logs hook/prompt content.\n",
                "BIN=",
            ),
            Self::Subagent => concat!(
                "#!/usr/bin/env bash\n",
                "# SubagentStart context adapter installed by codebase-memory-mcp.\n",
                "# Fail-open: it never blocks or logs hook/prompt content.\n",
                "BIN=",
            ),
        }
    }

    const fn batch_description(self) -> &'static str {
        match self {
            Self::Gate => "PreToolUse search and read coverage adapter",
            Self::Session => "SessionStart context adapter",
            Self::Subagent => "SubagentStart context adapter",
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

const POSIX_SUFFIX: &str = concat!(
    "\n",
    "[ -x \"$BIN\" ] || exit 0\n",
    "\"$BIN\" hook-augment 2>/dev/null\n",
    "exit 0\n",
);

/// The session script released before the scripts ran the binary.
pub const RELEASED_SESSION_SCRIPT: &str = concat!(
    "#!/usr/bin/env bash\n",
    "# SessionStart hook: remind agent to use codebase-memory-mcp tools.\n",
    "# Installed by codebase-memory-mcp. Fires on startup/resume/clear/compact.\n",
    "cat << 'REMINDER'\n",
    "CRITICAL - Code Discovery Protocol:\n",
    "1. ALWAYS use codebase-memory-mcp tools FIRST for ANY code exploration:\n",
    "   - search_graph(name_pattern/label/qn_pattern) to find functions/classes/routes\n",
    "   - trace_path(function_name, mode=calls|data_flow|cross_service) for call chains\n",
    "   - get_code_snippet(qualified_name) for exact symbol source (precise ranges)\n",
    "   - query_graph(query) for complex Cypher patterns\n",
    "   - get_architecture(aspects) for project structure\n",
    "   - search_code(pattern) for text search (graph-augmented grep)\n",
    "2. Use Grep/Glob/Read freely for text, configs, non-code files, and\n",
    "   always Read a file before editing it.\n",
    "3. If a project is not indexed yet, run index_repository FIRST.\n",
    "REMINDER\n",
);

/// The subagent script released before the scripts ran the binary.
pub const RELEASED_SUBAGENT_SCRIPT: &str = concat!(
    "#!/usr/bin/env bash\n",
    "# SubagentStart hook: tell subagents to use codebase-memory-mcp tools.\n",
    "# Installed by codebase-memory-mcp. Fires when any subagent is spawned.\n",
    "# SubagentStart injects context via JSON additionalContext, not plain stdout.\n",
    "cat << 'REMINDER'\n",
    "{\"hookSpecificOutput\":{\"hookEventName\":\"SubagentStart\",",
    "\"additionalContext\":\"Code discovery: prefer codebase-memory-mcp tools ",
    "(search_graph, trace_path, get_code_snippet, query_graph, get_architecture, ",
    "search_code) over grep/file-read for navigating code. Use Grep/Glob/Read for ",
    "text, configs, and non-code files.\"}}\n",
    "REMINDER\n",
);

/// The text of a Claude Code hook script for one platform.
pub(crate) fn current_hook_script(
    script: ClaudeScript,
    binary_path: &str,
    windows: bool,
) -> HookResult<String> {
    let text = if windows {
        let binary = escape_batch_value(binary_path, BUF_8K)?;
        let description = script.batch_description();
        format!(
            "@echo off\r\n\
             setlocal DisableDelayedExpansion\r\n\
             REM {description} installed by codebase-memory-mcp.\r\n\
             REM Fail-open: it never blocks or logs hook or prompt content.\r\n\
             set \"BIN={binary}\"\r\n\
             if not exist \"%BIN%\" exit /b 0\r\n\
             \"%BIN%\" hook-augment 2>NUL\r\n\
             exit /b 0\r\n"
        )
    } else {
        let binary = shell_quote_word(binary_path, BUF_8K)?;
        format!("{}{binary}{POSIX_SUFFIX}", script.posix_prefix())
    };
    fit(text, BUF_8K)
}

/// The text of a Claude Code hook script for this platform.
pub fn build_current_hook_script(
    script: ClaudeScript,
    binary_path: &str,
) -> HookResult<String> {
    current_hook_script(script, binary_path, cfg!(windows))
}

/// The gate script released with a double-quoted binary path. A path with a
/// double quote was never written in this shape.
pub fn build_released_gate_script(binary_path: &str) -> HookResult<String> {
    if binary_path.contains('"') {
        return Err(HookError);
    }
    fit(
        format!(
            "{}\"{binary_path}\"{POSIX_SUFFIX}",
            ClaudeScript::Gate.posix_prefix()
        ),
        BUF_8K,
    )
}

/// The released texts that still count as ours for one script.
pub fn released_hook_scripts(
    script: ClaudeScript,
    binary_path: &str,
) -> Vec<String> {
    match script {
        ClaudeScript::Gate => build_released_gate_script(binary_path)
            .into_iter()
            .collect(),
        ClaudeScript::Session => vec![RELEASED_SESSION_SCRIPT.to_owned()],
        ClaudeScript::Subagent => vec![RELEASED_SUBAGENT_SCRIPT.to_owned()],
    }
}

/// An adapter script that runs `<binary> hook-augment <arguments>` and
/// fails open. `title` is the comment line that names the adapter.
fn adapter_script(
    title: &str,
    binary_path: &str,
    arguments: &str,
    windows: bool,
) -> HookResult<String> {
    let text = if windows {
        let binary = powershell_quote_word(binary_path, BUF_8K)?;
        format!(
            "# {title} installed by codebase-memory-mcp.\n\
             $bin = {binary}\n\
             if (-not (Test-Path -LiteralPath $bin -PathType Leaf)) {{ exit 0 }}\n\
             & $bin hook-augment {arguments} 2>$null\n\
             exit 0\n"
        )
    } else {
        let binary = shell_quote_word(binary_path, BUF_8K)?;
        format!(
            "#!/bin/sh\n\
             # {title} installed by codebase-memory-mcp.\n\
             BIN={binary}\n\
             [ -x \"$BIN\" ] || exit 0\n\
             exec \"$BIN\" hook-augment {arguments} 2>/dev/null\n"
        )
    };
    fit(text, BUF_8K)
}

pub(crate) fn augment_session_script(
    binary_path: &str,
    windows: bool,
) -> HookResult<String> {
    adapter_script(
        "SessionStart adapter",
        binary_path,
        "--event SessionStart",
        windows,
    )
}

pub fn build_augment_session_script(binary_path: &str) -> HookResult<String> {
    augment_session_script(binary_path, cfg!(windows))
}

pub(crate) fn augment_coverage_script(
    binary_path: &str,
    windows: bool,
) -> HookResult<String> {
    adapter_script(
        "PostToolUse view adapter",
        binary_path,
        "--dialect augment",
        windows,
    )
}

pub fn build_augment_coverage_script(binary_path: &str) -> HookResult<String> {
    augment_coverage_script(binary_path, cfg!(windows))
}

pub(crate) fn cline_hook_path_for(
    cline_root: &(impl AsRef<std::path::Path> + ?Sized),
    event: &str,
    windows: bool,
) -> HookResult<std::path::PathBuf> {
    let extension = if windows { ".ps1" } else { "" };
    let mut path = cline_root.as_ref().as_os_str().to_owned();
    path.push(format!("/hooks/{event}{extension}"));
    if path.len() < BUF_1K {
        Ok(path.into())
    } else {
        Err(HookError)
    }
}

/// `<cline root>/hooks/<event>`, with `.ps1` on Windows.
pub fn cline_hook_path(
    cline_root: &(impl AsRef<std::path::Path> + ?Sized),
    event: &str,
) -> HookResult<std::path::PathBuf> {
    cline_hook_path_for(cline_root, event, cfg!(windows))
}

pub(crate) fn cline_context_script(
    binary_path: &str,
    event: &str,
    windows: bool,
) -> HookResult<String> {
    adapter_script(
        &format!("Cline {event} context adapter"),
        binary_path,
        &format!("--dialect cline --event {event}"),
        windows,
    )
}

pub fn build_cline_context_script(
    binary_path: &str,
    event: &str,
) -> HookResult<String> {
    cline_context_script(binary_path, event, cfg!(windows))
}

#[cfg(test)]
#[path = "scripts_test.rs"]
mod tests;
