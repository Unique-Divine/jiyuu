# Prepare Tabs for Mobile

Use this workflow when the user wants to continue existing Herdr chats from a
phone. Give each chat its own tab by default, so it gets the full screen. If
the user asks for two chats per tab, see [Two Chats per Tab](#two-chats-per-tab).
Desktop and phone clients share the workspace layout, so apply changes only at
the user's request.

Follow the Herdr session check in [SKILL.md](SKILL.md) before reading or
changing the live layout.

## Split the Tabs

Run the [flatten command](local-machine.md#flatten-agent-tabs). Preview first,
then apply:

```bash
just --justfile "$DOTFILES/justfile" herdr-flatten --tabs 0-5
just --justfile "$DOTFILES/justfile" herdr-flatten --tabs 0-5 --run
```

Leave out `--tabs` to split every tab in the workspace. When the user names
only some tabs, split those and say which other tabs still hold several chats.

Each extra chat gets a tab right after its original, with the same label. Tell
the user as soon as the split is done, since they can switch to the phone
before the renaming finishes.

## Name Chats by Topic

After a split, sibling tabs share the original tab's label, and long-running
chats often drift from their opening prompt. Pane IDs remain stable when a chat
moves within its workspace, whereas tab numbers shift with position.

Follow [Name and Describe Open Chats](chat-names.md) to inspect each chat's
latest turns, protect referenced `agent.name` addresses, and assign clear
labels:

```bash
herdr pane rename <pane-id> "<concise description up to 44 chars>"
herdr agent rename <pane-id> <agent-slug>   # only when unreferenced
herdr tab rename <tab-id> 0-<suffix>        # suffix up to 18 chars
```

Set both `tab.label` and `pane.label` on single-chat mobile tabs. The narrow
phone tab bar displays `0-<suffix>` using the tab's live position, while the
**Go to agent** overlay and plugin `herdr-jiyuu` display `pane.label` directly.

## Verify and Report

List the tabs and agents again. Check that every chat is still open, each tab
holds the intended number of chats, numbers run from 0 without gaps or
repeats, and the user's focus did not change.

End with a summary that reads well on a phone. Use a list, not a table, and
group the tabs:

- **Waiting on you:** What each chat needs from the user.
- **Working:** What each chat is doing.
- **Finished or idle:** The topic only.

Include the old label when it changed. Report any tab that still has more than
one pane, including shells.

## Two Chats per Tab

Two evenly split panes can still work on a phone. Three make chat text and
scrollback hard to use. The flatten command always leaves one chat per tab, so
move the excess chats yourself:

1. List tabs and panes with `herdr tab list --workspace <workspace-id>` and
   `herdr pane list --workspace <workspace-id>`. Keep the focused chat in its
   original tab, and leave terminal panes where they are.
2. Move each excess chat with
   `herdr pane move <pane-id> --new-tab --no-focus --label 0-<suffix>`.
3. Place each new tab beside its original. Drag it in the desktop tab bar, or
   call socket method `tab.move` with a stable `tab_id` and an `insert_index`.
   The index is a zero-based gap in the current order. To place a tab right
   after the one at position `i`, pass `i + 1`.

For Moshi connection or session discovery, follow the mobile branch of agent
skill `ud`.
