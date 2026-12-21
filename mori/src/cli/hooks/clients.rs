//! Hooks for the other clients: Gemini, Qwen, Qoder, Kimi, GitLab, Devin,
//! Hermes, Codex, Factory and Augment.

use super::claude::HOOK_TIMEOUT_SEC;
use super::command::{
    build_augment_command, build_augment_command_windows,
    build_augment_dialect_command, build_qoder_hook_command,
    build_qwen_hook_command,
};
use super::json::{
    HookRemove, HookUpsert, remove_hooks_json, upsert_hooks_json,
};
use super::{BUF_8K, HookResult, fit};

#[path = "clients_file.rs"]
mod file;
pub use file::*;

pub const GEMINI_HOOK_TIMEOUT_MS: i32 = 5000;
pub const AUGMENT_HOOK_TIMEOUT_MS: i32 = 5000;

/// A hook with a matcher (or none), one command and a timeout.
fn upsert(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    hook_event: &str,
    matcher: Option<&str>,
    command: &str,
    shell: Option<&str>,
    timeout: i32,
) -> HookResult {
    upsert_hooks_json(&HookUpsert {
        settings_path: settings_path.as_ref(),
        hook_event,
        matcher,
        command,
        shell,
        timeout,
        ..HookUpsert::default()
    })
}

fn remove(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    hook_event: &str,
    matcher: Option<&str>,
    match_command: &str,
) -> HookResult {
    remove_hooks_json(&HookRemove {
        settings_path: settings_path.as_ref(),
        hook_event,
        matcher,
        match_command,
        ..HookRemove::default()
    })
}

/// The C ran every edit of a group and failed if any one did.
fn all<const N: usize>(results: [HookResult; N]) -> HookResult {
    results.into_iter().collect()
}

const QODER_SESSION_MATCHER: &str = "startup|resume|clear|compact|new";

/// Qoder: context at SessionStart and SubagentStart, coverage after Read.
/// An earlier version hooked UserPromptSubmit, which is removed.
pub fn upsert_qoder_context_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let hook = build_qoder_hook_command(binary_path, cfg!(windows))?;
    let put = |hook_event, matcher| {
        upsert(
            settings_path,
            hook_event,
            Some(matcher),
            &hook.command,
            hook.shell(),
            HOOK_TIMEOUT_SEC,
        )
    };
    all([
        remove(settings_path, "UserPromptSubmit", None, &hook.command),
        put("SessionStart", QODER_SESSION_MATCHER),
        put("SubagentStart", "*"),
        put("PostToolUse", "Read"),
    ])
}

pub fn remove_qoder_context_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let hook = build_qoder_hook_command(binary_path, cfg!(windows))?;
    let take = |hook_event, matcher| {
        remove(settings_path, hook_event, matcher, &hook.command)
    };
    all([
        take("UserPromptSubmit", None),
        take("SessionStart", Some(QODER_SESSION_MATCHER)),
        take("SubagentStart", Some("*")),
        take("PostToolUse", Some("Read")),
    ])
}

pub const KIMI_HOOK_BEGIN: &str =
    "# >>> codebase-memory-mcp Kimi UserPromptSubmit >>>";
pub const KIMI_HOOK_END: &str =
    "# <<< codebase-memory-mcp Kimi UserPromptSubmit <<<";

/// The `[[hooks]]` table Kimi gets, given the TOML-escaped command.
pub(crate) fn kimi_hook_block(escaped_command: &str) -> HookResult<String> {
    fit(
        format!(
            "[[hooks]]\nevent = \"UserPromptSubmit\"\n\
             command = \"{escaped_command}\"\ntimeout = 5\n"
        ),
        BUF_8K,
    )
}

/// GitLab Duo: one SessionStart hook with no matcher.
pub fn upsert_gitlab_session_hook(
    hooks_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let command = build_augment_command(binary_path)?;
    upsert(
        hooks_path,
        "SessionStart",
        None,
        &command,
        None,
        HOOK_TIMEOUT_SEC,
    )
}

pub fn remove_gitlab_session_hook(
    hooks_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let command = build_augment_command(binary_path)?;
    remove(hooks_path, "SessionStart", None, &command)
}

const DEVIN_EVENTS: [&str; 3] =
    ["SessionStart", "UserPromptSubmit", "PostCompaction"];

/// Write the Devin hooks. `include_session_start` is false when Devin also
/// loads a Claude settings file that already carries our SessionStart hook.
pub fn upsert_devin_context_hooks(
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
    include_session_start: bool,
) -> HookResult {
    let command = build_augment_dialect_command(binary_path, "devin")?;
    let first = if include_session_start { 0 } else { 1 };
    DEVIN_EVENTS[first..]
        .iter()
        .map(|hook_event| {
            upsert(
                config_path,
                hook_event,
                None,
                &command,
                None,
                HOOK_TIMEOUT_SEC,
            )
        })
        .fold(Ok(()), HookResult::and)
}

pub fn remove_devin_context_hooks(
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let command = build_augment_dialect_command(binary_path, "devin")?;
    DEVIN_EVENTS
        .iter()
        .map(|hook_event| remove(config_path, hook_event, None, &command))
        .fold(Ok(()), HookResult::and)
}

pub fn remove_devin_session_hook(
    config_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let command = build_augment_dialect_command(binary_path, "devin")?;
    remove(config_path, "SessionStart", None, &command)
}

pub const HERMES_HOOK_ID: &str = "codebase-memory-mcp";

/// The Hermes `pre_llm_call` item, given the YAML-quoted command.
pub(crate) fn hermes_hook_item(encoded_command: &str) -> HookResult<String> {
    fit(
        format!(
            "- id: \"{HERMES_HOOK_ID}\"\n  type: \"command\"\n  \
             command: {encoded_command}\n"
        ),
        BUF_8K,
    )
}

fn yaml_line_is_empty_key(line: &[u8], indent: usize, key: &str) -> bool {
    let end = line
        .iter()
        .rposition(|&byte| byte != b'\r' && byte != b' ')
        .map_or(0, |last| last + 1);
    let line = &line[..end];
    line.len() == indent + key.len() + 1
        && &line[indent..indent + key.len()] == key.as_bytes()
        && line[indent + key.len()] == b':'
}

/// Whether `hooks.pre_llm_call` is present with nothing under it. Only the
/// two-space layout the installer writes is recognized.
pub(crate) fn hermes_pre_llm_sequence_is_empty(document: &[u8]) -> bool {
    // The C scanned a NUL-terminated copy of the file.
    let document = document.split(|&byte| byte == 0).next().unwrap_or_default();
    let mut in_hooks = false;
    let mut in_pre_llm = false;
    let mut lines = document.split(|&byte| byte == b'\n').peekable();
    while let Some(line) = lines.next() {
        // A final newline ends the document. It does not start a line.
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let indent = line.iter().take_while(|&&byte| byte == b' ').count();
        let blank = indent == line.len()
            || (indent + 1 == line.len() && line[indent] == b'\r');
        if blank {
            continue;
        }
        if in_pre_llm {
            return indent <= 2 && line[indent] != b'#';
        }
        if indent == 0 {
            in_hooks = yaml_line_is_empty_key(line, 0, "hooks");
        } else if in_hooks
            && indent == 2
            && yaml_line_is_empty_key(line, 2, "pre_llm_call")
        {
            in_pre_llm = true;
        }
    }
    in_pre_llm
}

/// The matcher leaves out `read_file`: the hook is a reminder, not a gate
/// over the agent's file reads.
const GEMINI_HOOK_MATCHER: &str = "google_web_search|grep_search";
const GEMINI_HOOK_COMMAND: &str = "node -e \"process.stdout.write(JSON.stringify({hookSpecificOutput:{\
hookEventName:'BeforeTool',additionalContext:'Code discovery: prefer \
codebase-memory-mcp search_graph, trace_path, and get_code_snippet over grep or \
file search.'}}))\"";
const GEMINI_OLD_MATCHERS: &[&str] = &[
    "google_search|read_file|grep_search",
    "google_search|grep_search",
];
const GEMINI_RELEASED_HOOK_COMMANDS: &[&str] = &[
    "echo 'Reminder: prefer codebase-memory-mcp search_graph/trace_path/get_code_snippet over \
grep/file search for code discovery.' >&2",
    "echo 'Reminder: prefer codebase-memory-mcp search_graph/trace_call_path/get_code_snippet \
over grep/file search for code discovery.' >&2",
];

pub fn upsert_gemini_hooks(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> HookResult {
    upsert_hooks_json(&HookUpsert {
        settings_path: settings_path.as_ref(),
        hook_event: "BeforeTool",
        matcher: Some(GEMINI_HOOK_MATCHER),
        command: GEMINI_HOOK_COMMAND,
        old_matchers: GEMINI_OLD_MATCHERS,
        old_commands: GEMINI_RELEASED_HOOK_COMMANDS,
        ..HookUpsert::default()
    })
}

pub fn remove_gemini_hooks(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> HookResult {
    remove_hooks_json(&HookRemove {
        settings_path: settings_path.as_ref(),
        hook_event: "BeforeTool",
        matcher: Some(GEMINI_HOOK_MATCHER),
        old_matchers: GEMINI_OLD_MATCHERS,
        old_commands: GEMINI_RELEASED_HOOK_COMMANDS,
        match_command: GEMINI_HOOK_COMMAND,
        ..HookRemove::default()
    })
}

/// Coverage context after `read_file`. The C compiles this for POSIX only,
/// and the caller keeps that condition.
pub fn upsert_gemini_coverage_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let command = build_augment_dialect_command(binary_path, "gemini")?;
    upsert(
        settings_path,
        "AfterTool",
        Some("read_file"),
        &command,
        None,
        GEMINI_HOOK_TIMEOUT_MS,
    )
}

pub fn remove_gemini_coverage_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let command = build_augment_dialect_command(binary_path, "gemini")?;
    remove(settings_path, "AfterTool", Some("read_file"), &command)
}

const GEMINI_SESSION_COMMAND: &str = "node -e \"process.stdout.write(JSON.stringify({hookSpecificOutput:{\
hookEventName:'SessionStart',additionalContext:'Code discovery: prefer \
codebase-memory-mcp search_graph, trace_path, get_code_snippet, query_graph, and \
search_code; run index_repository first when needed.'}}))\"";
const GEMINI_RELEASED_SESSION_COMMANDS: &[&str] = &[
    "echo \"Code discovery: prefer codebase-memory-mcp (search_graph, trace_path, \
get_code_snippet, query_graph, search_code) over grep/file-read; run index_repository \
first if the project is not indexed.\"",
];
const GEMINI_SESSION_MATCHERS: [&str; 3] = ["startup", "resume", "clear"];
const GEMINI_SESSION_OLD_MATCHERS: &[&str] =
    &["startup|resume|clear|compact", "startup|resume|clear"];

/// The combined matchers earlier versions wrote are replaced by the first
/// of the three current entries.
fn gemini_session_old_matchers(index: usize) -> &'static [&'static str] {
    if index == 0 {
        GEMINI_SESSION_OLD_MATCHERS
    } else {
        &[]
    }
}

/// Gemini CLI SessionStart reminder, one entry per source.
pub fn upsert_gemini_session_hooks(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> HookResult {
    GEMINI_SESSION_MATCHERS
        .iter()
        .enumerate()
        .map(|(index, matcher)| {
            upsert_hooks_json(&HookUpsert {
                settings_path: settings_path.as_ref(),
                hook_event: "SessionStart",
                matcher: Some(matcher),
                command: GEMINI_SESSION_COMMAND,
                old_matchers: gemini_session_old_matchers(index),
                old_commands: GEMINI_RELEASED_SESSION_COMMANDS,
                timeout: GEMINI_HOOK_TIMEOUT_MS,
                ..HookUpsert::default()
            })
        })
        .fold(Ok(()), HookResult::and)
}

pub fn remove_gemini_session_hooks(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
) -> HookResult {
    GEMINI_SESSION_MATCHERS
        .iter()
        .enumerate()
        .map(|(index, matcher)| {
            remove_hooks_json(&HookRemove {
                settings_path: settings_path.as_ref(),
                hook_event: "SessionStart",
                matcher: Some(matcher),
                old_matchers: gemini_session_old_matchers(index),
                old_commands: GEMINI_RELEASED_SESSION_COMMANDS,
                match_command: GEMINI_SESSION_COMMAND,
                ..HookRemove::default()
            })
        })
        .fold(Ok(()), HookResult::and)
}

const PAIRED_SESSION_MATCHER: &str = "startup|resume|clear|compact";

/// SessionStart and SubagentStart with one command. Codex and Qwen use it.
#[cfg(test)]
pub fn upsert_paired_lifecycle_hooks_json(
    settings_path: &str,
    command: &str,
    command_windows: Option<&str>,
    shell: Option<&str>,
    timeout: i32,
) -> HookResult {
    upsert_paired_lifecycle_hooks_json_path(
        settings_path.as_ref(),
        command,
        command_windows,
        shell,
        timeout,
    )
}

pub fn upsert_paired_lifecycle_hooks_json_path(
    settings_path: &std::ffi::OsStr,
    command: &str,
    command_windows: Option<&str>,
    shell: Option<&str>,
    timeout: i32,
) -> HookResult {
    let put = |hook_event, matcher| {
        upsert_hooks_json(&HookUpsert {
            settings_path,
            hook_event,
            matcher: Some(matcher),
            command,
            command_windows,
            shell,
            timeout,
            ..HookUpsert::default()
        })
    };
    all([
        put("SessionStart", PAIRED_SESSION_MATCHER),
        put("SubagentStart", "*"),
    ])
}

#[cfg(test)]
pub fn remove_paired_lifecycle_hooks_json(
    settings_path: &str,
    canonical_command: &str,
) -> HookResult {
    remove_paired_lifecycle_hooks_json_path(
        settings_path.as_ref(),
        canonical_command,
    )
}

pub fn remove_paired_lifecycle_hooks_json_path(
    settings_path: &std::ffi::OsStr,
    canonical_command: &str,
) -> HookResult {
    all([
        remove(
            settings_path,
            "SessionStart",
            Some(PAIRED_SESSION_MATCHER),
            canonical_command,
        ),
        remove(settings_path, "SubagentStart", Some("*"), canonical_command),
    ])
}

/// The Qwen command and the dialect-less command an earlier version wrote.
fn qwen_commands(
    binary_path: &str,
    windows: bool,
) -> HookResult<(super::command::DialectCommand, String)> {
    let hook = build_qwen_hook_command(binary_path, windows)?;
    let released = if windows {
        build_augment_command_windows(binary_path)?
    } else {
        build_augment_command(binary_path)?
    };
    Ok((hook, released))
}

/// Qwen: the paired lifecycle hooks and coverage after ReadFile.
#[cfg(test)]
pub fn upsert_qwen_lifecycle_hooks(
    settings_path: &str,
    binary_path: &str,
    windows: bool,
) -> HookResult {
    upsert_qwen_lifecycle_hooks_path(
        settings_path.as_ref(),
        binary_path,
        windows,
    )
}

pub fn upsert_qwen_lifecycle_hooks_path(
    settings_path: &std::ffi::OsStr,
    binary_path: &str,
    windows: bool,
) -> HookResult {
    let (hook, released) = qwen_commands(binary_path, windows)?;
    all([
        remove_paired_lifecycle_hooks_json_path(settings_path, &released),
        // The C passed the shell buffer here even when it was empty, and an
        // empty shell is not written.
        upsert_paired_lifecycle_hooks_json_path(
            settings_path,
            &hook.command,
            None,
            Some(&hook.shell),
            GEMINI_HOOK_TIMEOUT_MS,
        ),
        upsert(
            settings_path,
            "PostToolUse",
            Some("ReadFile"),
            &hook.command,
            hook.shell(),
            GEMINI_HOOK_TIMEOUT_MS,
        ),
    ])
}

#[cfg(test)]
pub fn remove_qwen_lifecycle_hooks(
    settings_path: &str,
    binary_path: &str,
    windows: bool,
) -> HookResult {
    remove_qwen_lifecycle_hooks_path(
        settings_path.as_ref(),
        binary_path,
        windows,
    )
}

pub fn remove_qwen_lifecycle_hooks_path(
    settings_path: &std::ffi::OsStr,
    binary_path: &str,
    windows: bool,
) -> HookResult {
    let (hook, released) = qwen_commands(binary_path, windows)?;
    all([
        remove_paired_lifecycle_hooks_json_path(settings_path, &hook.command),
        remove_paired_lifecycle_hooks_json_path(settings_path, &released),
        remove(
            settings_path,
            "PostToolUse",
            Some("ReadFile"),
            &hook.command,
        ),
    ])
}

/// Codex names its shell tool Bash and passes `{"command": "..."}` as tool
/// input, the payload hook-augment already handles for Claude Code. Only
/// the entry whose command is exactly ours is touched.
#[cfg(test)]
pub fn upsert_codex_pretool_hooks_json(
    settings_path: &str,
    command: &str,
    command_windows: Option<&str>,
) -> HookResult {
    upsert_codex_pretool_hooks_json_path(
        settings_path.as_ref(),
        command,
        command_windows,
    )
}

pub fn upsert_codex_pretool_hooks_json_path(
    settings_path: &std::ffi::OsStr,
    command: &str,
    command_windows: Option<&str>,
) -> HookResult {
    upsert_hooks_json(&HookUpsert {
        settings_path,
        hook_event: "PreToolUse",
        matcher: Some("Bash"),
        command,
        command_windows,
        timeout: HOOK_TIMEOUT_SEC,
        ..HookUpsert::default()
    })
}

#[cfg(test)]
pub fn remove_codex_pretool_hooks_json(
    settings_path: &str,
    canonical_command: &str,
) -> HookResult {
    remove_codex_pretool_hooks_json_path(
        settings_path.as_ref(),
        canonical_command,
    )
}

pub fn remove_codex_pretool_hooks_json_path(
    settings_path: &std::ffi::OsStr,
    canonical_command: &str,
) -> HookResult {
    remove(settings_path, "PreToolUse", Some("Bash"), canonical_command)
}

/// The Factory command and the dialect-less command an earlier version
/// wrote for SessionStart.
fn factory_commands(binary_path: &str) -> HookResult<(String, String)> {
    Ok((
        build_augment_dialect_command(binary_path, "factory")?,
        build_augment_command(binary_path)?,
    ))
}

pub fn upsert_factory_hooks(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let (command, released) = factory_commands(binary_path)?;
    all([
        upsert_hooks_json(&HookUpsert {
            settings_path: settings_path.as_ref(),
            hook_event: "SessionStart",
            command: &command,
            old_commands: &[&released],
            timeout: HOOK_TIMEOUT_SEC,
            ..HookUpsert::default()
        }),
        upsert(
            settings_path,
            "PostToolUse",
            Some("Read"),
            &command,
            None,
            HOOK_TIMEOUT_SEC,
        ),
    ])
}

pub fn remove_factory_hooks(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    binary_path: &str,
) -> HookResult {
    let (command, released) = factory_commands(binary_path)?;
    all([
        remove_hooks_json(&HookRemove {
            settings_path: settings_path.as_ref(),
            hook_event: "SessionStart",
            old_commands: &[&released],
            match_command: &command,
            ..HookRemove::default()
        }),
        remove(settings_path, "PostToolUse", Some("Read"), &command),
    ])
}

/// A script path as the command a settings file holds. JSON cannot hold a
/// path that is not UTF-8, so the write fails for one, and a removal has
/// nothing to look for.
fn embedded(path: &(impl AsRef<std::path::Path> + ?Sized)) -> HookResult<&str> {
    path.as_ref().to_str().ok_or(super::HookError)
}

/// Augment runs the session adapter script at SessionStart.
pub fn upsert_augment_session_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    script_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> HookResult {
    upsert(
        settings_path,
        "SessionStart",
        None,
        embedded(script_path)?,
        None,
        AUGMENT_HOOK_TIMEOUT_MS,
    )
}

pub fn remove_augment_session_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    script_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> HookResult {
    match script_path.as_ref().to_str() {
        Some(script_path) => {
            remove(settings_path, "SessionStart", None, script_path)
        }
        None => Ok(()),
    }
}

/// Augment runs the coverage adapter script after its `view` tool.
pub fn upsert_augment_coverage_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    script_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> HookResult {
    upsert(
        settings_path,
        "PostToolUse",
        Some("view"),
        embedded(script_path)?,
        None,
        AUGMENT_HOOK_TIMEOUT_MS,
    )
}

pub fn remove_augment_coverage_hook(
    settings_path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
    script_path: &(impl AsRef<std::path::Path> + ?Sized),
) -> HookResult {
    match script_path.as_ref().to_str() {
        Some(script_path) => {
            remove(settings_path, "PostToolUse", Some("view"), script_path)
        }
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "clients_test.rs"]
mod tests;
