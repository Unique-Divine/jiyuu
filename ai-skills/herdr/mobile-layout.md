# Prepare Tabs for Mobile

Use this workflow when the user wants to continue existing Herdr chats from a
phone. One pane gives the chat more room. Two evenly split panes can still
work. Three panes make chat text and scrollback hard to use. Desktop and phone
clients share the workspace layout, so apply changes only at the user's request.

Follow the Herdr session check in [SKILL.md](SKILL.md) before reading or
changing the live layout.

1. List tabs and panes in the requested workspace with
   `herdr tab list --workspace <workspace-id>` and
   `herdr pane list --workspace <workspace-id>`. Default to two recognized
   agent chats per tab. Use one when requested. Keep standalone terminal
   panes in their original tabs, and report any tab that still has more
   than two total panes. Prefer keeping the focused chat in its original tab.
2. Move excess chats into individual tabs with
   `herdr pane move <pane-id> --new-tab --no-focus`. Pass
   `--label <project-label>` to carry the project name into the new tab.
   On the numbered fork, use the project's label with a single-digit prefix,
   such as `1 project`, so Herdr can recalculate the displayed number.
   For one chat per tab, use the preview and apply commands in
   [Flatten agent tabs](local-machine.md#flatten-agent-tabs).
3. Group tabs by project suffix in the order each project first appears.
   Preserve order within each group. Drag tabs in the desktop tab bar, or
   check `herdr api schema --json` for socket method `tab.move`. The method
   accepts a stable `tab_id` and an `insert_index`. The index selects a
   zero-based gap in the current order. To move a tab rightward into
   zero-based position `i`, pass `i + 1`.
4. Verify the final tab order, chat counts, and focus. The moves preserve
   the running pane processes.

For Moshi connection or session discovery, follow the mobile branch of agent
skill `ud`.
