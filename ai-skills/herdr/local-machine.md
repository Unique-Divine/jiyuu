# Herdr on this machine

Use these local sources when answering questions about Herdr configuration,
commands, or behavior. Prefer direct evidence over remembered defaults.

## Evidence order

1. For the user's effective configuration, read managed file
   `$DOTFILES/herdr-cfg/config.toml`. The file is intentionally
   self-documenting: comments preserve the meaning of available settings, and
   uncommented values are deliberate overrides. It is linked to runtime path
   `~/.config/herdr/config.toml`.
2. For defaults and command syntax supported by the installed binary, run
   command `herdr --default-config`, command `herdr --help`, or the relevant
   nonmutating command-group help.
3. For implementation details and fuller documentation, inspect source checkout
   `$DOTFILES/herdr`.
4. Reconcile versions before applying source-checkout findings to the installed
   binary. Draft source and documentation may describe unreleased behavior.

Reading files and printing help or the default config does not require
`HERDR_ENV=1`. Commands that inspect or control a live Herdr session do require
a Herdr-managed pane, as described in `SKILL.md`.

## Local paths

- Managed config:
  `$DOTFILES/herdr-cfg/config.toml`
- Local config notes:
  `$DOTFILES/herdr-cfg/README.md`
- Herdr source checkout:
  `$DOTFILES/herdr`
- Config data model and defaults:
  `$DOTFILES/herdr/src/config/model.rs`
- Commented default-config template:
  `$DOTFILES/herdr/src/main.rs`
- API protocol schema: `herdr api schema --json`. Run it with the client
  whose API you want to inspect.

For key bindings and defaults, read the managed config, then compare it
with the installed client's help and default config.

## Configuration changes

When the user requests a local configuration change, edit managed file
`$DOTFILES/herdr-cfg/config.toml`, preserve its explanatory
comment style, and validate it with:

```bash
HERDR_CONFIG_PATH="$DOTFILES/herdr-cfg/config.toml" \
  herdr config check
```

Reloading the running server with command `herdr server reload-config` is a live
session-control action. Perform the `HERDR_ENV=1` check first.

## Flatten agent tabs

For requests such as "flatten my tabs" or "one agent per tab", use the
dotfiles command instead of selecting panes and destination tabs manually.
Run it inside Herdr, after the environment check in `SKILL.md`:

```bash
just --justfile "$DOTFILES/justfile" herdr-flatten
just --justfile "$DOTFILES/justfile" herdr-flatten --run
```

The first command previews moves in the calling pane's live workspace. The
second applies them. When the user requests flattening, run the preview,
inspect the plan, and apply it within that authorization. A request to inspect
or preview the layout authorizes only the first command.

Add `--tabs 0-5,8` to either command to split only the tabs whose labels start
with those numbers. The command stops if a number matches no tab.

The command keeps one recognized agent per existing tab, preferring the
focused agent, and moves each extra agent directly into a new tab with
`pane move --new-tab --no-focus`. It places the new tab right after the
original with the same label. With `--run`, it also corrects any tab number
in the workspace that no longer matches its position. These moves preserve
running processes and avoid creating placeholder shells. Repeating the
command after flattening plans no further moves.

Non-agent panes stay where they are and appear in the report. Tabs containing
shells may therefore still have multiple panes. Do not close those panes as
part of flattening. If the user requests exactly one pane per tab, explain
which non-agent panes remain before arranging any further changes.

The command refreshes the layout before each move and stops on a failed move
or a changed pane identity. Earlier successful moves remain applied. Inspect
the layout and rerun the preview before retrying; the command replans from
live state. It does not lock the layout against concurrent changes.

Implementation: `$DOTFILES/herdr-cfg/flatten.ts`. Run its tests with:

```bash
cd "$DOTFILES"
bun test herdr-cfg/flatten.test.ts
```

## Installed fork and Codex

Run `herdr build-info --json` to check the client's version, source, commit,
upstream baseline, and update command. Run `herdr status server --json` to
check the running server's version, protocol, and compatibility separately.
If an older binary lacks `build-info`, use `herdr --version` and compare its
SHA-256 with the executable from the verified fork release. On Windows, use
`Get-FileHash -Algorithm SHA256` on the installed and extracted executables.

On Herdr UD 0.9.9 and later, the in-app notice and release notes come from
stable releases in `Unique-Divine/dotfiles`. Detach and run `herdr update`
outside Herdr to verify and install the latest stable release on Unix or
Windows. The Windows update includes the bundled ConPTY runtime. An old
preview setting resolves to stable in `herdr channel show`. Run
`herdr channel set stable` to save the setting without installing. The command
`herdr channel set preview` fails and preserves the config. See [Dotfiles PR #309](https://github.com/Unique-Divine/dotfiles/pull/309).

On Unix, a compatible server keeps running after the client changes. If a
plain update needs to stop a server, it asks for confirmation in the terminal.
Use `herdr update --handoff` to opt into live handoff where supported. On Windows, running servers stay
active. Open a new terminal to use the updated client. Wait until sessions
are idle before restarting a server for server-side changes.

To move from 0.9.8 or earlier to a published build with the updater, run
`just herdr-install --ver VERSION` from the Dotfiles checkout on Linux, WSL,
or macOS. With no flags, `just herdr-install` builds and installs source.
On Windows, verify the release's `herdr-windows-x86_64.zip` against its
`checksums.txt` and extract it into a fresh directory. Run
`herdr.exe build-info --json` to check the Dotfiles source and compare the
version and commit with `release-metadata.json` before putting the new copy
on `PATH`. Keep `herdr.exe` with its bundled ConPTY files. See the [Herdr UD release guide](https://github.com/Unique-Divine/dotfiles/blob/main/herdr-release/README.md).

## Tab Controls

- Press `Ctrl+b`, then uppercase `T`, to rename the active tab. From a shell,
  use `herdr tab rename` with its stable tab ID.
- When the managed `herdr-jiyuu` plugin is installed and bound, press `Ctrl+b`,
  then lowercase `t`, to edit every tab and pane as text in Neovim. Press Enter
  on a tab to show its panes. Move entries with `J` and `K`, or `dd` and `p`.
  Use `:w` to apply the edits. It asks before closing panes left out of the list.
- For automation, use the `tab.move` API with a stable tab ID and a zero-based
  destination index. Use `herdr pane move` to move a pane between tabs.
- The fork's `goto_agents` binding opens the agent navigator. Read its binding
  from the active config.

## Codex Display and Session Hooks

The managed Codex defaults set configuration key `tui.alternate_screen` to
`"never"`. Codex reads this setting when its process starts and renders inline
so Herdr copy mode can scroll its output. Inline rendering works independently
of daemon mode.

Herdr's managed starts and restores, and the Zsh function `codex` for manual
launches, pass flag `--no-daemon` to keep session hooks tied to the launching
pane. See file `$DOTFILES/herdr-cfg/README.md` for applying these settings and
performing a server handoff.

Existing Codex processes survive live handoff with their original settings.
A shared Codex daemon can also retain another pane's inherited caller context.
When investigating that case, compare environment variable `CODEX_THREAD_ID` with live
API field `agent_session.value` before choosing a pane; do not infer identity from cwd
or recency alone. Use the verified explicit pane ID rather than a stale
`--current` context.

Do not edit the `herdr` source checkout merely to answer a configuration or
behavior question. Modify that checkout only when the user explicitly requests
Herdr source or documentation work.
