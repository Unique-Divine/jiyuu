//! Generic hook upsert and removal in `hooks.<Event>[]` JSON settings.
//!
//! Claude Code, Gemini CLI, Qwen, Qoder, Codex, Factory, Augment, Devin and
//! GitLab Duo all keep hooks in this shape:
//!
//! ```json
//! {"hooks": {"<Event>": [{"matcher": "...", "hooks": [{"type": "command",
//!   "command": "..."}]}]}}
//! ```

use crate::config_json_like::ElementRemoval;
use std::ffi::OsStr;

use super::node::Node;
use super::{HookError, HookResult};

#[path = "json_file.rs"]
mod file;

/// One hook entry to write. Mirrors the C `hooks_upsert_args_t`.
#[derive(Clone, Copy, Debug, Default)]
pub struct HookUpsert<'a> {
    pub settings_path: &'a OsStr,
    pub hook_event: &'a str,
    /// `None` writes an entry with no `matcher` key.
    pub matcher: Option<&'a str>,
    pub command: &'a str,
    pub command_windows: Option<&'a str>,
    /// Written as `shell` when present and not empty.
    pub shell: Option<&'a str>,
    /// Written as `args` when not empty, and part of the identity.
    pub command_args: &'a [&'a str],
    /// Matchers earlier versions wrote. Entries using them are also ours.
    pub old_matchers: &'a [&'a str],
    /// Exact commands earlier versions wrote, always without `args`.
    pub old_commands: &'a [&'a str],
    /// Written as `timeout` when positive.
    pub timeout: i32,
    /// The command that identifies our entry. Defaults to `command`.
    pub match_command: Option<&'a str>,
}

/// One hook identity to remove. Mirrors the C `hooks_remove_args_t`.
#[derive(Clone, Copy, Debug, Default)]
pub struct HookRemove<'a> {
    pub settings_path: &'a OsStr,
    pub hook_event: &'a str,
    pub matcher: Option<&'a str>,
    pub old_matchers: &'a [&'a str],
    pub old_commands: &'a [&'a str],
    pub match_command: &'a str,
    pub match_args: &'a [&'a str],
}

/// The settings document at `path`, or `None` when the file is missing.
pub(super) fn read_settings(path: &OsStr) -> HookResult<Option<Vec<u8>>> {
    file::read(path)
}

/// What makes a hook ours. The matcher alone never does, because users pick
/// the same catch-all and lifecycle matchers. Ownership always needs the
/// exact command bytes an installer wrote.
struct Identity<'a> {
    matcher: Option<&'a str>,
    old_matchers: &'a [&'a str],
    command: &'a str,
    args: &'a [&'a str],
    old_commands: &'a [&'a str],
}

fn args_equal(hook: &Node, expected: &[&str]) -> bool {
    let args = hook.get("args");
    if expected.is_empty() {
        return args.is_none();
    }
    args.and_then(Node::as_array).is_some_and(|args| {
        args.len() == expected.len()
            && args
                .iter()
                .zip(expected)
                .all(|(arg, expected)| arg.as_str() == Some(*expected))
    })
}

impl Identity<'_> {
    /// The index of the first hook of `entry` that is ours.
    fn find(&self, entry: &Node) -> Option<usize> {
        if let Some(current) = self.matcher {
            let matcher = entry.get("matcher")?.as_str()?;
            if matcher != current && !self.old_matchers.contains(&matcher) {
                return None;
            }
        }
        entry.get("hooks")?.as_array()?.iter().position(|hook| {
            let command = hook.get("command").and_then(Node::as_str);
            let kind = hook.get("type").and_then(Node::as_str);
            let (Some(command), Some("command")) = (command, kind) else {
                return false;
            };
            (command == self.command && args_equal(hook, self.args))
                || (self.old_commands.contains(&command)
                    && args_equal(hook, &[]))
        })
    }

    /// Remove every hook that is ours from an event array. An entry goes
    /// too when that leaves it with no hooks and nothing but the keys an
    /// installer writes. Returns the removals in the order they happened,
    /// each indexed against the array as the one before left it.
    fn remove_all(&self, event: &mut Vec<Node>) -> Vec<ElementRemoval<'static>> {
        let mut removals = Vec::new();
        let mut index = 0;
        while index < event.len() {
            let mut entry_removed = false;
            while let Some(hook) = self.find(&event[index]) {
                let hooks = event[index]
                    .get_mut("hooks")
                    .and_then(Node::as_array_mut)
                    .expect("find matched inside this hooks array");
                hooks.remove(hook);
                removals.push(ElementRemoval {
                    index,
                    nested: Some(("hooks", hook)),
                });
                if hooks.is_empty()
                    && outer_is_canonical(&event[index], self.matcher.is_some())
                {
                    event.remove(index);
                    removals.push(ElementRemoval {
                        index,
                        nested: None,
                    });
                    entry_removed = true;
                    break;
                }
            }
            if !entry_removed {
                index += 1;
            }
        }
        removals
    }
}

fn outer_is_canonical(entry: &Node, has_matcher: bool) -> bool {
    let Node::Object(members) = entry else {
        return false;
    };
    members.len() == if has_matcher { 2 } else { 1 }
        && entry
            .get("hooks")
            .is_some_and(|hooks| hooks.as_array().is_some())
        && (!has_matcher
            || matches!(entry.get("matcher"), Some(Node::String(_))))
}

/// The `hooks.<event>` array of a settings document. `Ok(None)` means the
/// document has no such array yet. A `hooks` value that is not an object or
/// an event value that is not an array is an error: it is not ours to fix.
fn event_array(
    document: &[u8],
    hook_event: &str,
) -> HookResult<Option<Vec<Node>>> {
    let root = Node::parse(document)?;
    if !root.is_object() {
        return Err(HookError);
    }
    let Some(hooks) = root.get("hooks") else {
        return Ok(None);
    };
    if !hooks.is_object() {
        return Err(HookError);
    }
    match hooks.get(hook_event) {
        None => Ok(None),
        Some(Node::Array(event)) => Ok(Some(event.clone())),
        Some(_) => Err(HookError),
    }
}

fn hook_entry(args: &HookUpsert<'_>) -> Node {
    let mut hook = vec![
        ("type".to_owned(), Node::str("command")),
        ("command".to_owned(), Node::str(args.command)),
    ];
    if !args.command_args.is_empty() {
        let values = args.command_args.iter().map(|arg| Node::str(arg));
        hook.push(("args".to_owned(), Node::Array(values.collect())));
    }
    if let Some(command_windows) = args.command_windows {
        hook.push(("command_windows".to_owned(), Node::str(command_windows)));
    }
    if let Some(shell) = args.shell.filter(|shell| !shell.is_empty()) {
        hook.push(("shell".to_owned(), Node::str(shell)));
    }
    if args.timeout > 0 {
        hook.push(("timeout".to_owned(), Node::Signed(args.timeout.into())));
    }
    let mut entry = Vec::new();
    if let Some(matcher) = args.matcher {
        entry.push(("matcher".to_owned(), Node::str(matcher)));
    }
    entry.push(("hooks".to_owned(), Node::Array(vec![Node::Object(hook)])));
    Node::Object(entry)
}

/// Splice one event array into the settings file, or drop the event when
/// the array is empty. The write fails if the file no longer holds
/// `expected`, so a concurrent edit is never overwritten.
fn write_event(
    settings_path: &OsStr,
    hook_event: &str,
    event: Vec<Node>,
    expected: Option<&[u8]>,
) -> HookResult {
    #[cfg(test)]
    prewrite::run(settings_path);
    let raw = if event.is_empty() {
        None
    } else {
        Some(Node::Array(event).pretty()?)
    };
    file::edit_event(settings_path, hook_event, raw.as_deref(), expected)
}

/// Replace every entry we own under `hooks.<event>` with one current entry.
/// Foreign entries stay, and so do comments and formatting outside the
/// event array.
pub fn upsert_hooks_json(args: &HookUpsert<'_>) -> HookResult {
    let document = file::read(args.settings_path)?;
    let mut event = match &document {
        Some(document) => event_array(document, args.hook_event)?,
        None => None,
    }
    .unwrap_or_default();
    Identity {
        matcher: args.matcher,
        old_matchers: args.old_matchers,
        command: args.match_command.unwrap_or(args.command),
        args: args.command_args,
        old_commands: args.old_commands,
    }
    .remove_all(&mut event);
    event.push(hook_entry(args));
    write_event(
        args.settings_path,
        args.hook_event,
        event,
        document.as_deref(),
    )
}

/// Remove every entry we own under `hooks.<event>`. A missing file, a
/// missing `hooks` object and a missing event are all success, and the file
/// is written only when something was removed. Entries that stay keep
/// their bytes, so the file keeps its indentation and comments. The C
/// printed the whole array again, four spaces from column 0.
pub fn remove_hooks_json(args: &HookRemove<'_>) -> HookResult {
    let Some(document) = file::read(args.settings_path)? else {
        return Ok(());
    };
    let Some(mut event) = event_array(&document, args.hook_event)? else {
        return Ok(());
    };
    let removals = Identity {
        matcher: args.matcher,
        old_matchers: args.old_matchers,
        command: args.match_command,
        args: args.match_args,
        old_commands: args.old_commands,
    }
    .remove_all(&mut event);
    if removals.is_empty() {
        return Ok(());
    }
    if event.is_empty() {
        // Drops the event key.
        return write_event(
            args.settings_path,
            args.hook_event,
            event,
            Some(&document),
        );
    }
    #[cfg(test)]
    prewrite::run(args.settings_path);
    // The indexes come from `Node`, the bytes from the editor's own
    // parser. Where the two read a file differently the edit could delete
    // or comment out a user's entry, so the result must parse to `event`.
    file::remove_elements(
        args.settings_path,
        args.hook_event,
        &removals,
        Some(&document),
        |edited| {
            event_array(edited, args.hook_event)
                .is_ok_and(|edited| edited.as_ref() == Some(&event))
        },
    )
}

/// The C `cbm_set_hook_json_prewrite_hook_for_testing`: run a callback
/// between the read and the next write to stand in for a concurrent editor.
#[cfg(test)]
pub(super) mod prewrite {
    use std::cell::RefCell;
    use std::ffi::OsStr;

    type Callback = Box<dyn FnOnce(&OsStr)>;

    thread_local! {
        static HOOK: RefCell<Option<Callback>> = const { RefCell::new(None) };
    }

    /// Arm `hook` for the next write on this thread.
    pub(in super::super) fn once(hook: impl FnOnce(&OsStr) + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run(settings_path: &OsStr) {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook(settings_path);
        }
    }
}

#[cfg(test)]
#[path = "json_test.rs"]
mod tests;
