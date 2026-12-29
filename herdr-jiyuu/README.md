# Herdr Jiyuu (自由)

Vim-style control for [Herdr](https://herdr.dev), the terminal multiplexer for
coding agents, by [Unique Divine](https://uniquedivine.com).

- **Tab editor:** edit your tabs and panes as text in Neovim. Move them, close
  them, and save with `:w`.
- **Quick pickers:** jump to any pane or agent by number, search, or `j` and `k`.
- **Layouts:** spread split panes evenly, tmux-style.

![The tab editor with one pane moved to another tab and one pane marked to close](assets/tab-editor.png)

Panes keep running when they move. Jiyuu (自由) means "freedom" in Japanese, and
it is also the name of [my tools repository](https://github.com/Unique-Divine/jiyuu).

This is a Herdr plugin and a command-line tool. It uses Herdr's public API, so
it works with standard Herdr as well as my Herdr UD fork. It is a personal tool,
and its commands may change between versions.

## Requirements

- A Unix environment with a running Herdr session.
- Herdr 0.9.5 or later for plugin installation.
- Linux or macOS. The binary uses Unix sockets; native Windows is unsupported.

## Install

### Prebuilt Release

Pick the target for your operating system and CPU. The Linux binaries also
work in WSL.

| Platform | Target |
| --- | --- |
| Linux x86-64 | `x86_64-unknown-linux-musl` |
| Linux ARM64 | `aarch64-unknown-linux-musl` |
| macOS Intel | `x86_64-apple-darwin` |
| macOS Apple Silicon | `aarch64-apple-darwin` |

From an empty directory, download the archive and verify its SHA-256 checksum.
Set the `target` variable to the value for your platform.

```bash
version=0.4.2
target=x86_64-unknown-linux-musl
archive="herdr-jiyuu-v$version-$target.tar.gz"
base="https://github.com/Unique-Divine/jiyuu/releases/download/herdr-jiyuu/v$version"
curl -fSLO "$base/$archive"
curl -fSLO "$base/SHA256SUMS"
awk -v name="$archive" '$2 == name { print }' SHA256SUMS |
  shasum -a 256 -c -
```

To verify that the release workflow built the archive from the release tag,
use the GitHub CLI before extracting it.

```bash
gh attestation verify "$archive" --repo Unique-Divine/jiyuu \
  --source-ref "refs/tags/herdr-jiyuu/v$version" \
  --signer-workflow Unique-Divine/jiyuu/.github/workflows/herdr-jiyuu-release.yml
```

Versions 0.4.0 and 0.4.1 were released from `Unique-Divine/dotfiles`. Use that
repository in the download and verification commands for them.

Extract and install the executable after verification succeeds.

```bash
tar -xzf "$archive"
mkdir -p "$HOME/.local/bin"
install -m 755 herdr-jiyuu "$HOME/.local/bin/herdr-jiyuu"
"$HOME/.local/bin/herdr-jiyuu" --version
"$HOME/.local/bin/herdr-jiyuu" plugin register
```

The archive and registration command require no Rust toolchain. Add
`~/.local/bin` to `PATH` to invoke the CLI by name. Copy the plugin bindings
below into your Herdr configuration to use the keyboard shortcuts.

### Build from GitHub

With Rust and Cargo installed, Herdr can build and register the source plugin
at a pinned release tag.

```bash
herdr plugin install Unique-Divine/jiyuu/herdr-jiyuu --ref herdr-jiyuu/v0.4.2
```

### Build from crates.io

When the version is available on crates.io, use Cargo to build the executable.

```bash
cargo install herdr-jiyuu --version 0.4.2 --locked
herdr-jiyuu plugin register
```

### Switch or Refresh Registration

Command `herdr-jiyuu plugin register` writes a manifest pointing to the
installed executable under `$XDG_DATA_HOME/herdr-jiyuu/plugin`, which defaults
to `~/.local/share/herdr-jiyuu/plugin`. Run the command again after updating a
prebuilt or Cargo-installed binary. Direct CLI commands also work without
registration.

Use `herdr plugin list --json` to inspect the registration before changing
routes. Remove the GitHub-source installation with
`herdr plugin uninstall unique-divine.herdr-jiyuu`, or remove a local
registration with `herdr plugin unlink unique-divine.herdr-jiyuu`.

### Upgrade from herdr-tmux

This plugin was named `herdr-tmux` through version 0.3.1. Herdr treats the new
name as a different plugin, so remove the old one and update your key bindings.

1. Install `herdr-jiyuu` and run `herdr-jiyuu plugin register`.
2. In Herdr's `config.toml`, change `unique-divine.herdr-tmux` to
   `unique-divine.herdr-jiyuu` in each binding. Action names are the same.
3. Run `herdr server reload-config`.
4. Remove the old plugin with `herdr plugin unlink unique-divine.herdr-tmux`. If
   Herdr installed it from GitHub, use `herdr plugin uninstall` instead.

### Local Development

```bash
just plugin-link
```

This builds the release binary and links the source directory. Run the recipe
from `herdr-jiyuu`. Herdr's `plugin link` command does not build source itself.
After editing Rust code, run `just build`. After editing the manifest, run
`just plugin-link` again.

## Usage

Run these commands from a Herdr custom key binding or a Herdr-managed pane:

```bash
herdr-jiyuu layout even-vertical
herdr-jiyuu layout even-horizontal
herdr-jiyuu focus-pane
herdr-jiyuu focus-agent
herdr-jiyuu edit-tabs
```

`even-vertical` stacks panes top-to-bottom. `even-horizontal` spreads panes
left-to-right. Both commands unzoom the active tab, preserve its focused pane,
and restore the original layout if a recoverable mutation fails.

Command `herdr-jiyuu focus-pane` lists panes in the active tab from top to bottom,
then left to right, including shell terminals. Its table shows a quick-jump
badge, focused-pane marker, harness, status, pane ID, and title. Pane IDs are
location labels; digits `0` through `9` select the first ten matching rows.
Use `j`/`k` or arrows and Enter to reach every pane, with no pane count limit.
Press `/` to search the displayed fields. Digits are text in search mode;
Enter or Escape returns to navigation, and Escape or `:q` in navigation
closes.
The picker stays open until selection or cancellation and refreshes metadata
once per second. A one-pane tab and selecting the active pane are successful
no-ops. Before changing focus, it validates the selected pane's tab and
terminal identity.

Command `herdr-jiyuu focus-agent` lists every live agent in the session.
The columns are Agent, Harness, Status, Tab, and Title. Agent shows the jump
number and an asterisk for the focused agent; Harness shows its detected kind.
Titles fit the popup width and end with an ellipsis when truncated.
The tab position follows `keys.switch_tab`. Range `0..8` renders `t0` through
`t8`, while `1..9` renders `t1` through `t9`. The first ten idle, done, or
blocked agents in list order get jump numbers `0` through `9`. Press a
number to focus that agent, including across workspaces or tabs. Use `j`/`k`
or the arrow keys and Enter to focus any row, including working and unknown
agents. The table scrolls to keep the highlighted row visible. `:q` closes
the picker. Before focusing, the picker confirms the selected agent still
occupies its pane.

Press `/` to search the title, harness, status, or tab label. Matching ignores
case and includes title text beyond the popup width. While editing a query,
digits are text. Enter or Tab returns to navigation, and `:q` closes the
picker from there. Digit assignments follow the matching rows and are
independent of scroll position.

Both popup pickers request 116 columns by 42 rows. Herdr clamps that size to
the available terminal area. The search line reserves its right side for the
visible row range and total, such as `1-14/14` or `↑21-26/50↓`. Arrows show
that more matching rows are above or below the viewport, even with a long
query. Narrow layouts hide location and harness columns before clipping the
destination title. Tiny layouts keep the selected row visible first.

Agent metadata refreshes once per second while the popup is open. Digits
follow the refreshed statuses, and the highlight follows the selected
agent's pane and terminal identity. Filtering uses the local snapshot.
The plugin lists agents in the current session; the native Go To menu can
also aggregate connected machines.

The Tab column shows `t0` when all listed agents share a workspace and `t0_w6`
when agents span multiple workspaces. Status icons and colors are:

| Status | Icon | Foreground | Jump number |
| --- | --- | --- | --- |
| Working | ↻ | Default terminal color | Blank |
| Idle | . | Cyan | Bold |
| Done | ✓ | Cyan | Bold |
| Blocked | ! | Amber | Bold |
| Unknown | ? | Cyan | Blank |

Headings and status text are bold. Jump numbers match their status foreground.
Redirected output has no ANSI styling. The picker uses simple
Unicode symbols without requiring an icon font.

For development or tests outside a Herdr-managed pane, pass the command-line
overrides `--socket-path`, `--tab-id`, and `--pane-id`.

The `reorder-tabs` plugin action opens **Tabs · Neovim**. The buffer groups
tabs by workspace and shows each tab's pane count and agent status. Run
`herdr-jiyuu edit-tabs` to open the editor directly in a pane.

Press Enter on a tab to show or hide its panes. Agents have a filled dot and
a bold name. Terminals have a hollow dot and dimmed text.

- **Move:** press `J` or `K` to move a pane or tab, or cut it with `dd` and
  paste it with `p`. Press `V` first to select several rows. Processes keep
  running when their pane moves.
- **Close:** delete a row with `dd` and leave it out. Deleting a tab's row
  deletes its panes too. Press `u` to bring rows back before saving.
- **Save:** `:w` applies the changes, `:wq` applies them and closes the editor,
  and `:q!` discards them. Saving asks for confirmation only when panes will
  close. Closing a pane ends its processes and cannot be undone.

Deleted panes close at the same time. A Codex or Claude chat gets Ctrl+C to
stop its turn and clear any draft, then `/exit`. Its pane closes once it exits,
or after a few seconds if it does not.

Use `/` to search. Yellow notes and the bottom bar show what saving will change.
Keep workspace headings in order and one or more panes in each workspace. A tab
closes when its last pane leaves. Pane order within a tab is not saved. Reopen
the editor if the session's tabs or panes changed before saving.

Moving tabs between workspaces requires a Herdr server that supports API
method `tab.reorder`. Older servers can reorder tabs within each workspace.
The editor uses `nvim` from the server's
`PATH`. When that points to a mise shim or `nvim` is missing, it tries the
Neovim installation resolved by mise.

## Plugin bindings

Add these commands to Herdr's `config.toml`, then reload the configuration:

```toml
[[keys.command]]
key = "prefix+="
type = "plugin_action"
command = "unique-divine.herdr-jiyuu.even-vertical"
description = "even vertical pane layout"

[[keys.command]]
key = "prefix+_"
type = "plugin_action"
command = "unique-divine.herdr-jiyuu.even-horizontal"
description = "even horizontal pane layout"

[[keys.command]]
key = "prefix+q"
type = "plugin_action"
command = "unique-divine.herdr-jiyuu.focus-pane"
description = "select pane by number"

[[keys.command]]
key = "prefix+a"
type = "plugin_action"
command = "unique-divine.herdr-jiyuu.focus-agent"
description = "select agent by number"

[[keys.command]]
key = "prefix+t"
type = "plugin_action"
command = "unique-divine.herdr-jiyuu.reorder-tabs"
description = "reorder tabs"
```

Plugin actions open pickers over the active pane. Plugin context identifies the
underlying tab and pane even though the popup has no pane ID. Explicit CLI
targets take precedence over plugin context, which takes precedence over shell
identity variables. Existing direct shell and popup bindings remain supported.
No startup hooks or background services run.

## Development and releases

Run `just test`, `just lint`, and `just build`. Run `just release-check` before
publishing; it verifies the independently packaged crate and performs Cargo's
publish dry run. The recipe expects committed changes.

See [RELEASING.md](RELEASING.md) for release commands and live smoke checks.

## License

BSD-2-Clause. See [LICENSE](LICENSE).
