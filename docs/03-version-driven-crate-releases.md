# ADR 03: Release herdr-jiyuu When Its Version Changes on Main

## Status

Accepted

## Context

Crate `herdr-jiyuu` is released in two places. GitHub hosts four prebuilt
archives that mise installs on each workstation, and crates.io hosts the source
package. Both must come from the same commit.

Releasing version 0.4.0 took three manual steps after its PR merged: push tag
`herdr-jiyuu/v0.4.0`, wait for workflow `Herdr Jiyuu release`, then run command
`cargo publish` on a workstation with a saved crates.io login. Each step could be
forgotten or run from the wrong commit. The 0.4.0 crate and its GitHub archives
record different commits, although the plugin source is identical.

Four constraints shape the automation.

- **A crate version is permanent.** crates.io never replaces a published
  version. Yanking hides a version from new dependency resolution, but does not
  free the number.
- **The version is written in three files.** `Cargo.toml`, `Cargo.lock`, and
  `herdr-plugin.toml` must agree. Test
  `plugin::tests::manifest_versions_and_paths_match` and the `--locked` builds
  fail when they don't.
- **Published signatures name the tag.** The README tells users to verify an
  archive with `gh attestation verify --source-ref refs/tags/herdr-jiyuu/vX.Y.Z`.
  A release built from a branch fails that check.
- **GitHub does not chain workflows by default.** A tag created with
  `GITHUB_TOKEN` does not start workflows that listen for tag pushes. The same
  token can start a workflow through event `workflow_dispatch`.

## Decision

Release `herdr-jiyuu` when a commit on `main` carries a version that has no tag.
Field `package.version` in file `herdr-jiyuu/Cargo.toml` is the source of truth.
CI creates the tag from it, and the tag identifies the commit that both
registries publish. Merging a PR that changes the version is the release
decision.

```text
PR changes the version, merges to main
  |
  v
ci-test.yaml on main ....... plugin tests and Linux packages
  |  passes
  v
job tag-herdr-jiyuu ....... tag exists? stop
  |  no tag                 tag missing? create it at this commit
  |  workflow_dispatch on the tag
  v
herdr-jiyuu-release.yml ... build 4 targets -> attest -> GitHub release
  |  published
  v
job crate ................. on crates.io from this commit? stop
                            missing? OIDC token -> cargo publish
```

### Tagging

Job `tag-herdr-jiyuu` in file `.github/workflows/ci-test.yaml` runs only on
`main`, after the plugin's test and package jobs pass. Those jobs run when plugin
files changed. The tag job then compares the version with the tags on GitHub. If
CI fails on the commit that changed the version, a later plugin change that
passes still releases it, and so does running the CI workflow by hand on `main`.

A failed tag lookup fails the job. It never counts as a missing tag.

The job starts the release with `gh workflow run --ref TAG`. The release
workflow then runs on the tag, as it does for a tag pushed by hand. The archive
signatures name the tag, and the existing checks still confirm that the tag is on
`main` and matches the crate version.

### Publishing

Job `crate` in file `.github/workflows/herdr-jiyuu-release.yml` runs after the
GitHub release is public. It checks out the commit that built the archives and
runs `cargo publish --locked`. The GitHub release goes first because its failures
can be retried, while a crates.io version is final.

The job signs in with crates.io
[Trusted Publishing](https://crates.io/docs/trusted-publishing). GitHub issues an
OpenID Connect (OIDC) token that identifies the repository and workflow file.
crates.io exchanges it for a publishing token that expires after 30 minutes.
The repository stores no crates.io token.

### Permissions

The default token stays read-only. Each job that needs more asks for it.

- **Job `tag-herdr-jiyuu`:** `contents: write` to create the tag, and `actions: write`
  to start the release.
- **Job `publish`:** `contents: write` for the GitHub release, plus
  `id-token: write` and `attestations: write` for the signatures.
- **Job `crate`:** `id-token: write` to sign in to crates.io. It cannot write to
  the repository.

## Considered Options

- **Push a tag by hand.** The tag is an explicit release action, but it repeats
  the version that the PR already set, and it can point to the wrong commit. This
  path still works for recovery.
- **Choose the next version automatically.** The IaC repository does this for
  Terraform modules: each merged module change gets the next semantic version tag.
  That fits modules, which have no version file. For this crate, CI would have to
  commit three files back to `main`, and a README fix would use up a permanent
  crates.io version.
- **Push the tag with a personal or bot token.** The IaC repository does this
  too. The pushed tag would start the release without a dispatch, but the
  repository would have to store and rotate a token with write access.
- **Build the release directly from the push to `main`.** This needs no dispatch.
  The signatures would name `refs/heads/main`, which breaks the documented
  verification command.
- **Start the release with event `workflow_run`.** crates.io rejects Trusted
  Publishing tokens from `workflow_run` and `pull_request_target`.
- **Store a crates.io token as a repository secret.** This is less setup than
  Trusted Publishing, but the repository would hold a credential that works
  outside this workflow if it leaks.

## Consequences

A release needs one reviewed PR and no workstation login. The tag, the archives,
and the crate share a commit. Once a version has a tag, further merges with that
version release nothing, so several PRs can merge before the next version.

Merging a version change publishes it. Reviewers must treat a changed
`package.version` as approval to publish permanently. Anyone who can push to
`main` can therefore release the crate.

An owner must first register the workflow as a trusted publisher in the crate's
settings: repository `Unique-Divine/jiyuu` and workflow filename
`herdr-jiyuu-release.yml`. Renaming either one stops crate publishing until the
registration is updated. Trusted Publishing also requires an existing
crate, so the first version of any new crate is published by hand.

Each stage can be retried without publishing twice.

- **CI fails on `main` or a newer push replaces its queued run:** no tag exists.
  Fix `main` if needed, then run the CI workflow by hand on `main`.
- **The tag exists, but the release did not start:** later pushes find the tag and
  stop. Start the release by hand with
  `gh workflow run herdr-jiyuu-release.yml --ref herdr-jiyuu/vX.Y.Z`.
- **A build or the GitHub release fails:** rerun the failed jobs. A draft or
  public release is accepted only when its source commit and archive digests
  match the build.
- **The crate job fails:** rerun that job. If crates.io already has the version,
  the job passes only when the package records the same commit with no
  uncommitted changes.
- **The run is too old to rerun:** GitHub allows reruns for 30 days. After that,
  raise the version, because rebuilt archives can have different digests.
- **The tagged source is wrong:** raise the version and merge again. Do not move
  the tag.

Workstations do not upgrade on release. The dotfiles repository pins the archive
checksums in file `mise/mise.lock`, so a separate PR there adopts each version, as
its [ADR 03](https://github.com/Unique-Divine/dotfiles/blob/main/adr/03-mise-binary-versions.md)
describes.

This decision covers `herdr-jiyuu` only. It was made in the dotfiles repository,
which released version 0.4.1 this way. The plugin moved here in version 0.4.2,
because this repository holds the public tools. Tags, archives, and signatures for
0.4.1 and earlier stay in dotfiles.

- [Release guide](../herdr-jiyuu/RELEASING.md)
- [Automatic publishing issue](https://github.com/Unique-Divine/dotfiles/issues/361)
- [IaC module tag ADR](https://github.com/NibiruChain/iac/blob/main/docs/01-terraform-modules-from-git-tags.md)
- [crates.io Trusted Publishing RFC](https://rust-lang.github.io/rfcs/3691-trusted-publishing-cratesio.html)
