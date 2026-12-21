//! Claude Code hooks: pre-tool search, post-tool read, session, subagent.

use super::command::{
    claude_config_dir_path, config_child_path, resolve_hook_command,
    resolve_previous_hook_command, resolve_released_hook_command,
};
use super::json::{
    HookRemove, HookUpsert, remove_hooks_json, upsert_hooks_json,
};
use super::node::Node;
use super::scripts::ClaudeScript;
use super::{BUF_8K, ClaudeContext, HookError, HookResult, fit};

/// Search augmentation runs before Grep, Glob and Bash.
pub const HOOK_SEARCH_MATCHER: &str = "Grep|Glob|Bash";
/// Coverage context runs after Read. The entry also matches the graph tools
/// (`mcp__<server>__<tool>` or `mcp__plugin_<plugin>_<server>__<tool>`),
/// whose calls reset the drift reminder's search count.
pub const HOOK_READ_MATCHER: &str = "Read|mcp__.*codebase-memory-mcp__.*";
/// The backstop written to settings. The binary bounds itself well below.
pub const HOOK_TIMEOUT_SEC: i32 = 5;
/// The arguments of an exec-form Claude hook: `<binary> hook-augment`.
pub const CLAUDE_EXEC_ARGS: &[&str] = &["hook-augment"];

/// Matchers earlier versions wrote, recognized so an upgrade replaces them.
/// Installs up to v0.12 matched only Read in PostToolUse.
const OLD_READ_MATCHERS: &[&str] = &["Read"];
const OLD_SEARCH_MATCHERS: &[&str] =
    &["Grep|Glob|Read|Search", "Grep|Glob|Read", "Grep|Glob"];
const SESSION_MATCHERS: [&str; 4] = ["startup", "resume", "clear", "compact"];

/// The command a Claude hook runs and every command an earlier version
/// wrote for the same script.
struct Commands {
    /// The script command for this platform.
    shell: String,
    old: [String; 5],
}

impl Commands {
    fn resolve(
        context: &ClaudeContext<'_>,
        script: ClaudeScript,
    ) -> HookResult<Self> {
        let shell = resolve_hook_command(context, script.name())?;
        let previous = resolve_previous_hook_command(context, script.name())?;
        let released = resolve_released_hook_command(context, script.name())?;
        let previous_legacy =
            resolve_previous_hook_command(context, script.legacy_name())?;
        let released_legacy =
            resolve_released_hook_command(context, script.legacy_name())?;
        Ok(Self {
            old: [
                shell.clone(),
                released,
                previous,
                released_legacy,
                previous_legacy,
            ],
            shell,
        })
    }

    fn old(&self) -> [&str; 5] {
        self.old.each_ref().map(String::as_str)
    }
}

/// With a binary path the hook is exec form: the binary is the command and
/// `hook-augment` its one argument. Without, it is the script command.
fn exec_form<'a>(
    binary_path: Option<&'a str>,
    commands: &'a Commands,
) -> (&'a str, &'static [&'static str]) {
    match binary_path.filter(|path| !path.is_empty()) {
        Some(binary_path) => (binary_path, CLAUDE_EXEC_ARGS),
        None => (&commands.shell, &[]),
    }
}

/// Remove the exec-form hook of the binary a coordinated activation is
/// replacing. Nothing happens when there is none or it is the same binary.
fn remove_previous_exec_hook(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    hook_event: &str,
    matcher: &str,
    old_matchers: &[&str],
    binary_path: Option<&str>,
) -> HookResult {
    let Some(previous) = context.previous_binary.filter(|path| !path.is_empty())
    else {
        return Ok(());
    };
    if binary_path == Some(previous) {
        return Ok(());
    }
    remove_hooks_json(&HookRemove {
        settings_path,
        hook_event,
        matcher: Some(matcher),
        old_matchers,
        match_command: previous,
        match_args: CLAUDE_EXEC_ARGS,
        ..HookRemove::default()
    })
}

const TOOL_HOOKS: [(&str, &str, &[&str]); 2] = [
    ("PreToolUse", HOOK_SEARCH_MATCHER, OLD_SEARCH_MATCHERS),
    ("PostToolUse", HOOK_READ_MATCHER, OLD_READ_MATCHERS),
];

/// Run `edit` for each item. Like the C, every item is attempted and one
/// failure fails the whole call.
fn all<T>(
    items: impl IntoIterator<Item = T>,
    mut edit: impl FnMut(T) -> HookResult,
) -> HookResult {
    let mut result = Ok(());
    for item in items {
        result = result.and(edit(item));
    }
    result
}

/// Write the PreToolUse and PostToolUse hooks. With a binary path the hook
/// runs the binary directly, otherwise the gate script.
#[cfg(test)]
pub fn upsert_claude_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    upsert_claude_hooks_path(context, settings_path.as_ref(), binary_path)
}

pub fn upsert_claude_hooks_path(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    binary_path: Option<&str>,
) -> HookResult {
    let commands = Commands::resolve(context, ClaudeScript::Gate)?;
    let (command, command_args) = exec_form(binary_path, &commands);
    for (hook_event, matcher, old_matchers) in TOOL_HOOKS {
        remove_previous_exec_hook(
            context,
            settings_path,
            hook_event,
            matcher,
            old_matchers,
            binary_path,
        )?;
    }
    all(TOOL_HOOKS, |(hook_event, matcher, old_matchers)| {
        upsert_hooks_json(&HookUpsert {
            settings_path,
            hook_event,
            matcher: Some(matcher),
            command,
            command_args,
            old_matchers,
            old_commands: &commands.old(),
            timeout: HOOK_TIMEOUT_SEC,
            ..HookUpsert::default()
        })
    })
}

#[cfg(test)]
pub fn remove_claude_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    remove_claude_hooks_path(context, settings_path.as_ref(), binary_path)
}

pub fn remove_claude_hooks_path(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    binary_path: Option<&str>,
) -> HookResult {
    let commands = Commands::resolve(context, ClaudeScript::Gate)?;
    let (match_command, match_args) = exec_form(binary_path, &commands);
    all(TOOL_HOOKS, |(hook_event, matcher, old_matchers)| {
        remove_hooks_json(&HookRemove {
            settings_path,
            hook_event,
            matcher: Some(matcher),
            old_matchers,
            old_commands: &commands.old(),
            match_command,
            match_args,
        })
    })
}

/// Write the four SessionStart hooks, which remind the agent to use the
/// graph tools on every context reset.
#[cfg(test)]
pub fn upsert_session_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    upsert_session_hooks_path(context, settings_path.as_ref(), binary_path)
}

pub fn upsert_session_hooks_path(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    binary_path: Option<&str>,
) -> HookResult {
    let commands = Commands::resolve(context, ClaudeScript::Session)?;
    let (command, command_args) = exec_form(binary_path, &commands);
    all(SESSION_MATCHERS, |matcher| {
        remove_previous_exec_hook(
            context,
            settings_path,
            "SessionStart",
            matcher,
            &[],
            binary_path,
        )?;
        upsert_hooks_json(&HookUpsert {
            settings_path,
            hook_event: "SessionStart",
            matcher: Some(matcher),
            command,
            command_args,
            old_commands: &commands.old(),
            timeout: HOOK_TIMEOUT_SEC,
            ..HookUpsert::default()
        })
    })
}

#[cfg(test)]
pub fn remove_session_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    remove_session_hooks_path(context, settings_path.as_ref(), binary_path)
}

pub fn remove_session_hooks_path(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    binary_path: Option<&str>,
) -> HookResult {
    let commands = Commands::resolve(context, ClaudeScript::Session)?;
    let (match_command, match_args) = exec_form(binary_path, &commands);
    all(SESSION_MATCHERS, |matcher| {
        remove_hooks_json(&HookRemove {
            settings_path,
            hook_event: "SessionStart",
            matcher: Some(matcher),
            old_commands: &commands.old(),
            match_command,
            match_args,
            ..HookRemove::default()
        })
    })
}

/// Write the SubagentStart hook. Subagents do not fire SessionStart, so
/// this is how the reminder reaches them.
///
/// Matcher `*` is what a user would pick for their own catch-all hook, so
/// ownership is by command: a foreign `*` entry is never replaced.
#[cfg(test)]
pub fn upsert_claude_subagent_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    upsert_claude_subagent_hooks_path(
        context,
        settings_path.as_ref(),
        binary_path,
    )
}

pub fn upsert_claude_subagent_hooks_path(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    binary_path: Option<&str>,
) -> HookResult {
    let commands = Commands::resolve(context, ClaudeScript::Subagent)?;
    let (command, command_args) = exec_form(binary_path, &commands);
    remove_previous_exec_hook(
        context,
        settings_path,
        "SubagentStart",
        "*",
        &[],
        binary_path,
    )?;
    upsert_hooks_json(&HookUpsert {
        settings_path,
        hook_event: "SubagentStart",
        matcher: Some("*"),
        command,
        command_args,
        old_commands: &commands.old(),
        timeout: HOOK_TIMEOUT_SEC,
        ..HookUpsert::default()
    })
}

#[cfg(test)]
pub fn remove_claude_subagent_hooks(
    context: &ClaudeContext<'_>,
    settings_path: &str,
    binary_path: Option<&str>,
) -> HookResult {
    remove_claude_subagent_hooks_path(
        context,
        settings_path.as_ref(),
        binary_path,
    )
}

pub fn remove_claude_subagent_hooks_path(
    context: &ClaudeContext<'_>,
    settings_path: &std::ffi::OsStr,
    binary_path: Option<&str>,
) -> HookResult {
    let commands = Commands::resolve(context, ClaudeScript::Subagent)?;
    let (match_command, match_args) = exec_form(binary_path, &commands);
    remove_hooks_json(&HookRemove {
        settings_path,
        hook_event: "SubagentStart",
        matcher: Some("*"),
        old_commands: &commands.old(),
        match_command,
        match_args,
        ..HookRemove::default()
    })
}

fn session_hook_is_current(hook: &Node, command: &str, exec: bool) -> bool {
    let args = hook.get("args");
    let args_match = if exec {
        args.and_then(Node::as_array).is_some_and(|args| {
            args.len() == 1 && args[0].as_str() == Some(CLAUDE_EXEC_ARGS[0])
        })
    } else {
        args.is_none()
    };
    let timeout = match hook.get("timeout") {
        Some(Node::Signed(value)) => Some(*value),
        Some(Node::Unsigned(value)) => i64::try_from(*value).ok(),
        _ => None,
    };
    hook.get("type").and_then(Node::as_str) == Some("command")
        && hook.get("command").and_then(Node::as_str) == Some(command)
        && args_match
        && timeout == Some(HOOK_TIMEOUT_SEC.into())
}

/// Whether a parsed settings document holds all four current SessionStart
/// hooks.
fn session_hooks_complete(document: &[u8], command: &str, exec: bool) -> bool {
    let Ok(root) = Node::parse(document) else {
        return false;
    };
    let session = root
        .get("hooks")
        .and_then(|hooks| hooks.get("SessionStart"))
        .and_then(Node::as_array);
    let Some(session) = session else {
        return false;
    };
    SESSION_MATCHERS.iter().all(|matcher| {
        session.iter().any(|entry| {
            entry.get("matcher").and_then(Node::as_str) == Some(*matcher)
                && entry.get("hooks").and_then(Node::as_array).is_some_and(
                    |hooks| {
                        hooks.iter().any(|hook| {
                            session_hook_is_current(hook, command, exec)
                        })
                    },
                )
        })
    })
}

/// Whether `<config dir>/settings.json` holds all four current SessionStart
/// hooks with the expected command, arguments and timeout.
pub fn has_complete_claude_session_hooks(
    context: &ClaudeContext<'_>,
    home: &(impl AsRef<std::path::Path> + ?Sized),
    binary_path: Option<&str>,
) -> bool {
    let check = || -> HookResult<bool> {
        let config_dir = claude_config_dir_path(context, home);
        if config_dir.as_os_str().is_empty() {
            return Ok(false);
        }
        let binary_path = binary_path.filter(|path| !path.is_empty());
        let command = match binary_path {
            Some(binary_path) => fit(binary_path.to_owned(), BUF_8K)?,
            None => resolve_hook_command(context, ClaudeScript::Session.name())?,
        };
        let settings_path = config_child_path(&config_dir, "settings.json")?;
        let document = super::json::read_settings(settings_path.as_os_str())?
            .ok_or(HookError)?;
        Ok(session_hooks_complete(
            &document,
            &command,
            binary_path.is_some(),
        ))
    };
    check().unwrap_or(false)
}

#[cfg(test)]
#[path = "claude_test.rs"]
mod tests;
