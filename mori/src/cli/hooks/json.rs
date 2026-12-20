//! Generic hook upsert and removal in `hooks.<Event>[]` JSON settings.

use super::HookResult;

/// One hook entry to write. Mirrors the C `hooks_upsert_args_t`.
#[derive(Clone, Copy, Debug, Default)]
pub struct HookUpsert<'a> {
    pub settings_path: &'a str,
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
    pub settings_path: &'a str,
    pub hook_event: &'a str,
    pub matcher: Option<&'a str>,
    pub old_matchers: &'a [&'a str],
    pub old_commands: &'a [&'a str],
    pub match_command: &'a str,
    pub match_args: &'a [&'a str],
}

/// Replace every entry we own under `hooks.<event>` with one current entry.
/// Foreign entries, comments and formatting outside the event stay as is.
pub fn upsert_hooks_json(args: &HookUpsert<'_>) -> HookResult {
    todo!()
}

/// Remove every entry we own under `hooks.<event>`. A missing file, a
/// missing `hooks` object and a missing event are all success.
pub fn remove_hooks_json(args: &HookRemove<'_>) -> HookResult {
    todo!()
}
