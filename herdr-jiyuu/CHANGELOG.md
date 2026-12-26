# Changelog

## Unreleased

- Close the pane picker with `:q`, like the agent picker. Escape still works.

## 0.4.2

- Move the source, releases, and signatures from the dotfiles repository to
  [jiyuu](https://github.com/Unique-Divine/jiyuu/tree/main/herdr-jiyuu).
- Exit Codex and Claude chats before closing their panes in the tab editor. A
  chat that does not exit in time is closed as before.
- Close all deleted panes at the same time, even when one of them fails.
- Refuse to save when a pane changed while the confirmation was open.

## 0.4.1

- Publish the GitHub release and the Cargo crate from CI when a new version
  merges. The plugin behaves the same as 0.4.0.

## 0.4.0

- Rename the project from `herdr-tmux` to `herdr-jiyuu`. The crate, executable,
  plugin ID, and release tags all use the new name. See
  [Upgrade from herdr-tmux](README.md#upgrade-from-herdr-tmux).
- Show each tab's panes in the tab editor with Enter, and move panes between
  tabs and workspaces without restarting them.
- Close panes and tabs by deleting their rows. Saving asks first and names the
  panes that will close.
- Mark agents and terminals differently, and label workspace headings with their
  ID and machine.

## 0.3.1

- Close the agent picker with `:q` from the results. Press Tab to leave
  search and return to the results. Escape leaves the agent picker open.
  The separate pane picker still accepts Escape.

## 0.3.0

- Add a Neovim tab editor with workspace groups, agent status, and counts.
- Move whole tabs between workspaces on Herdr servers that support `tab.reorder`.

## 0.2.0

- Publish prebuilt Linux and macOS archives for x86-64 and ARM64, with
  SHA-256 checksums and GitHub build provenance.

- Number idle, done, and blocked agents in the agent picker. Use arrows,
  `j`/`k`, and Enter to open any agent.

- Enlarge both popup pickers to 116 columns by 42 rows, with visible row
  ranges, overflow arrows, and title-first constrained layouts.

- Add search, unlimited keyboard navigation, and agent status to pane quick
  jump. Keep pane IDs separate from digit shortcuts.

- Refresh open agent pickers while preserving the selected agent identity.
- Show query hints and a result count in the agent popup.

- Search the agent table by title, harness, status, or location with `/`.

- Remove the agent picker row limit.
- Keep the agent picker open until selection or cancellation.

## 0.1.0

- Add a Herdr plugin with even-layout actions and pane and agent popup pickers.
- Add `plugin register` for Cargo installations and `plugin open pane|agent`.
- Resolve plugin popup targets from Herdr's invocation context.
- Add CLI version reporting and locked build and release checks.
- Add agent table headings, colored status icons and jump numbers, compact tab
  labels, and terminal-width title truncation.

## 0.0.1

- Publish the standalone tmux-style layout CLI.
