# Release herdr-jiyuu

The Cargo crate and Herdr plugin share a version. The crate name on crates.io
is `herdr-jiyuu`, and the plugin ID is `unique-divine.herdr-jiyuu`.

## Prepare

1. Set the same version in `Cargo.toml` and `herdr-plugin.toml`, update the
   `Cargo.lock` entry for `herdr-jiyuu`, and update the changelog and
   installation examples.
2. Run `just release-check` from this directory on committed changes. Use
   `cargo package --list --locked` to confirm the package includes the
   plugin manifest, source, license, docs, lockfile, and fixtures.
3. In the PR, wait for jobs **herdr-jiyuu** and **herdr-jiyuu-package**. They test
   the plugin, build the Linux targets, and check the version. A release tag
   also builds the macOS targets and assembles the bundle.

## Publish

**Merging a new version to `main` publishes it.** A crates.io version is
permanent, so merge only when the release is ready.

1. CI passes on `main`, and job **tag-herdr-jiyuu** creates tag
   `herdr-jiyuu/vX.Y.Z` at that commit.
2. The [release workflow](../.github/workflows/herdr-jiyuu-release.yml) builds
   the archives and publishes the GitHub release.
3. Job **Publish crate to crates.io** publishes the same commit. It uses
   crates.io Trusted Publishing, so it needs no saved login.

If no tag appears, run the **CI** workflow by hand on `main`. If the tag exists
but no release run started, start it by hand:

```bash
gh workflow run herdr-jiyuu-release.yml --ref herdr-jiyuu/vX.Y.Z
```

[Why releases work this way](../docs/03-version-driven-crate-releases.md)

The workflow requires the tagged commit to be on `main` and the tag,
crate, and plugin versions to match. It signs build provenance for the
archives and records the source commit in the release notes. It checks
the live tag immediately before creating the draft and again after
comparing the uploaded asset digests, just before publication. The
release does not replace the repository's latest release for other tools.

A release contains four `herdr-jiyuu-vX.Y.Z-<target>.tar.gz` archives, each with
one executable named `herdr-jiyuu`, and a `SHA256SUMS` file.

- Linux x86-64 and ARM64 use targets `x86_64-unknown-linux-musl` and
  `aarch64-unknown-linux-musl`.
- macOS Intel and Apple Silicon use targets `x86_64-apple-darwin` and
  `aarch64-apple-darwin`.

If a job fails, rerun the failed jobs. The crate job skips a version that
crates.io already has from the same commit, and the GitHub job reuses its
release bundle. The job accepts an existing draft or release only when its
tag, source note, asset names, and digests all match the bundle. If an
interrupted upload leaves a partial draft, review and remove only that draft
before rerunning. The workflow never overwrites existing assets. Publish a
new version to change published assets.

## Verify the Published Release

Follow the [prebuilt installation instructions](README.md#prebuilt-release)
in a clean directory. Verify the checksum and GitHub attestation, then
verify the extracted binary's version.
To check the exact commit in the release notes as well, pass its full SHA
to the attestation verification command's `--source-digest` option.

Use a fresh named Herdr session with an isolated configuration and data
directory. Plugin registration is shared by sessions that use the same
configuration. Run `herdr-jiyuu plugin register` and check
`herdr plugin list --json`. The generated manifest should point at the
installed binary and have no build command.

In the test session, create two panes and report test agents with
`herdr pane report-agent`. Invoke the plugin actions with
`herdr plugin action invoke unique-divine.herdr-jiyuu.<id>`. Test digit
and Enter selection, `:q` cancellation in the agent picker, Escape
cancellation in the pane picker, and both layout directions. Run
layouts sequentially. Stop and delete the test session after verification.

Install the crate in a temporary folder too, with the new version number:

```bash
cargo install herdr-jiyuu --version X.Y.Z --locked --root "$(mktemp -d)"
```

For Herdr marketplace discovery, the manifest must be on the default branch
and the repository must have the `herdr-plugin` topic.
