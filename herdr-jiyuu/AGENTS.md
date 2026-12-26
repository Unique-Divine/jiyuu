# herdr-jiyuu working guide

Use the versioned GitHub binary for daily use to exercise the prebuilt
installation route. Keep this directory as the source development checkout.
Do not switch the live registration unless the user requests it.

## Registration and bindings

Plugin `unique-divine.herdr-jiyuu` provides five actions: `even-vertical`,
`even-horizontal`, `focus-pane`, `focus-agent`, and `reorder-tabs`. Key bindings
invoke these action IDs, so they work with either a published installation or a
local link. Bindings written for `unique-divine.herdr-tmux` need the new plugin
ID. See [Upgrade from herdr-tmux](README.md#upgrade-from-herdr-tmux).

Only one installation can own this plugin ID in a given Herdr configuration.
Inspect `herdr plugin list --json` before switching. Remove the existing
registration explicitly, using `plugin unlink` for a local link or
`plugin uninstall` for a GitHub installation.

Registration requires Herdr 0.9.5 or later. Prebuilt releases support x86-64
and ARM64 on Linux and macOS. Source builds require Rust and Cargo.

## Use a Published Release

Follow the [prebuilt installation instructions](README.md#prebuilt-release).
Verify the download before installing it and run the installed binary's
`plugin register` command. The generated manifest points to that executable
and has no build command.

To install and build the source plugin instead, remove the existing
registration and install a pinned tag:

```sh
herdr plugin install Unique-Divine/jiyuu/herdr-jiyuu --ref herdr-jiyuu/v0.4.2
```

Herdr downloads a managed checkout, builds it with locked dependencies, and
registers its actions. Changes in this development checkout do not affect that
installation. Update the pinned ref when intentionally adopting another
release. Release tags use the convention `herdr-jiyuu/vX.Y.Z`.

## Use the Local Checkout

After removing the current registration, build and link the local checkout:

```sh
cd herdr-jiyuu
just plugin-link
```

Run recipes from this directory. Recipe `plugin-link` builds the release binary
at `target/release/herdr-jiyuu` and links this source directory into Herdr.
It does not install the standalone CLI into `PATH`. Command `herdr plugin link`
alone does not build the binary.

After Rust changes, run `just build`. After manifest changes, run
`just plugin-link` to rebuild and refresh registration. Return to the published
installation with the commands above when development testing is finished.

Recipe `just install` separately installs the standalone CLI under
`~/.local/bin`; the local plugin uses the binary in this checkout instead.
Command `herdr-jiyuu plugin register` accepts the prebuilt, Cargo-installed,
or locally installed CLI. It refuses to replace a registration belonging to
another installation.

## Verification

Use the nearest `justfile`: `just test`, `just test-editor`, `just lint`, and
`just build`.
Before release, run `just release-check` on committed changes. See
`RELEASING.md` for publication and smoke-check instructions.

For simultaneous published and development testing, use an isolated Herdr
configuration and a fresh named test session. Registrations are shared across
sessions using the same configuration, so a separate session alone does not
protect the daily installation. Preserve the live registration and remove
test registrations and sessions after verification.

Before inspecting or controlling a live Herdr session, verify `HERDR_ENV=1`
and consult the Herdr skill. Use test panes for popup selection, cancellation,
and layout checks.

Dotfiles issues [59](https://github.com/Unique-Divine/dotfiles/issues/59) and [60](https://github.com/Unique-Divine/dotfiles/issues/60) track user configuration and
configurable styling. Dotfiles [issue 24](https://github.com/Unique-Divine/dotfiles/issues/24) remains open for broader plugin distribution requirements,
including prebuilt installation.
