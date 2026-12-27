# GitHub Conventions

Labels describe work across issues, pull requests, and GitHub Projects. Shared
area names let related work in different repositories appear in the same view.
Zones identify code within this repository. A zone name in another repository
does not imply the same paths.

## Label Families

| Prefix | Meaning | How It Is Assigned |
| --- | --- | --- |
| `A-` | Product or engineering area | Issue triage or PR paths where mapped |
| `Z-` | Repository code zone | Issue triage or PR paths where mapped |
| `M-` | Mission or milestone | Human or agent classification |
| `S-` | Issue status | Human or agent triage; never inherited from PRs |
| `prio-p` | Priority | Human or agent triage; never inherited from PRs |

The shared vocabulary lives in [agent skill gh-labels](ai-skills/gh-labels/SKILL.md).
Read this file before assigning repository-specific labels. Labels can overlap;
a Telegram MCP change receives the AI area, the MCP parent zone, and its Telegram
child zone.

## Code Checks

Code checks live in [the shared test workflow](.github/workflows/ci-test.yaml).
Its `changes` job detects affected projects once. Downstream jobs use those
outputs to select checks. Unaffected jobs skip runner allocation where possible.
The `test` and `mdtoc-test` jobs still print a reason and succeed because branch
protection requires those check names. Add a project's paths and shared
dependencies to its filters when adding checks. Workflow and root Just changes
match the shared path filters. Keep
workflow-level path restrictions out of Tests so PRs get the required checks.

Python type errors and warnings fail CI, with native diagnostics and summaries
uploaded as artifacts even when findings fail the check. The report recipes use
explicit `enforce` mode in CI; their default `report` mode remains available for
investigation. Environment setup, configuration errors, and checker failures
fail in both modes. Label validation and privileged issue/label
automation have separate workflows.

### Bun in CI

Composite action `.github/actions/setup-bun` installs Bun with mise from
`.github/mise/mise.toml`. File `.github/mise/mise.lock` holds the GitHub
release URL and checksum for each platform, and the install runs with
`--locked`. To change the version, edit `mise.toml`, run
`mise lock --platform linux-x64,linux-arm64,macos-arm64,windows-x64 bun` in
that directory and commit both files. The release workflows
(`mori-release.yml`, `mori-package-target.yml`, `encrypt-secrets-release.yml`)
check out other commits and run on macOS and Windows; they still use
`oven-sh/setup-bun` with their own version.

### Mori CI and Stack Landings

A ready PR runs the affected Mori C and linked Rust checks. Five linked
shards run in parallel. Tests, GraphQL and lint each have their own runner.
The parity shard also runs smoke tests. The replay shard also checks home
migration. PRs from this repository use x64 runners with the label set by
the repository variable `MORI_PR_RUNNER`. When the label
starts with `namespace-`, those jobs keep their compiler caches, Cargo
downloads, build output and the frozen C reference on Namespace cache
volumes and skip the GitHub cache steps. With a `namespace-profile-` label,
Mori C uses its own volume tagged `jiyuu-<repository_id>-mori-c`. The linked
shards share the profile's default volume so their snapshots cannot replace
the native test objects. Other providers use the GitHub cache steps.

A job can start with an empty volume, and then it builds from
scratch. Each job's summary says `Namespace cache volume: warm` or `empty`.
A PR from a fork, and every PR while the variable is empty, runs on GitHub's
Ubuntu arm64 runners with the GitHub caches. To move PRs back to GitHub's
runners, run `gh variable delete MORI_PR_RUNNER`; a job waiting for a
Namespace runner that will never come needs this and a new run.

The fork rule covers an unmodified workflow. A fork can edit the workflow in
its own PR and name the runner label, so the repository setting that requires
approval before a fork's workflows run is what keeps forks off the runner and
its cache volume. Read a fork's workflow changes before approving its run.
Routine pushes to `main` omit those jobs. The daily Tests run at 04:53 UTC
runs the Mori C and linked Rust suites on Ubuntu x64 and arm64 and the graph UI
typecheck against `main`. This is the first arm64 run for a change that landed
through a PR on x64.
Manual dispatch runs all project checks. Release branch pushes retain both
architectures. Tagged releases use the separate Mori release workflow.

Use one PR for a small batch of related changes. Use focused local tests while
editing and push once after the review round is ready. Use a forward stack when
its parts need separate review or can be understood more easily as separate PRs.

1. For a stack landing together, put `ci:stack-member` on **every** member,
   including the tip, while the PRs are drafts. The next ready or synchronize
   event skips just the heavy Mori C and linked Rust jobs. Label edits alone
   do not start Tests. If a member will land independently, remove the label
   and trigger a fresh PR run by moving it from draft to ready.
2. Record the PRs' reviewed heads, the target base SHA, and the landing tip
   SHA. Check that the tip contains the target base and each reviewed head.
   Record the dispatch against the branch at that tip, never against `main`.
3. Dispatch full Tests once on the landing tip. The default is arm64. When the
   change touches an ABI, architecture-dependent native flags, platform code,
   packaging, or a known platform-only failure, record why in the PR and
   pass `-f mori_both_arches=true`. Require both architectures for that run.

   ```sh
   gh workflow run ci-test.yaml --ref "$tip_branch"
   ```

4. Record the full run URL and verify that it succeeded on the exact tip.
   For each selected architecture, require successful jobs and steps in
   the latest attempt for the four Mori C jobs and all five linked shards.
   A full run splits the Mori C suites over jobs 1 to 3 and builds and
   smoke-tests the standalone binary in a fourth. The parity
   job must pass CLI parity and smoke and report the smoke result. The
   replay job must verify the pinned C reference harness, build the
   candidate, check home migration and pass public graph and tool replay.
   A skipped job or an unaffected-project result provides no test evidence.
   A green run on another commit counts when that commit has the same tree
   as the tip, which `git rev-parse "$sha^{tree}"` shows for each. This is
   the case when the tip differs only by merge commits that changed no
   file. Record both SHAs and set `tip_sha` to the commit the run tested.
   Check the base and the member heads again at landing. If they moved,
   update the candidate and its validation. Follow the usual review and
   branch protection rules for the merge.

These commands check the latest run attempt. Set `tip_sha` and `run` from
the landing receipt. Include `"x64"` in `arches` when the PR selects both.

```sh
arches='["arm64"]'
gh run view "$run" --repo Unique-Divine/jiyuu \
  --json event,headSha,status,conclusion,workflowDatabaseId,jobs,url |
  jq -er --arg tip "$tip_sha" --argjson arches "$arches" '
    . as $run |
    select(.workflowDatabaseId == 420922014 and .event == "workflow_dispatch"
      and .headSha == $tip and .status == "completed" and .conclusion == "success") |
    select(all($arches[]; . as $arch |
      all(
        {job: "Mori C 1", steps: ["Run candidate grammar and extraction suites"]},
        {job: "Mori C 2", steps: ["Run candidate grammar and extraction suites"]},
        {job: "Mori C 3", steps: ["Run candidate grammar and extraction suites"]},
        {job: "Mori C standalone", steps: ["Smoke-test the candidate standalone executable"]},
        {job: "jiyuu-mori linked", steps: ["Check linked"]},
        {job: "jiyuu-mori linked lint", steps: ["Lint linked"]},
        {job: "jiyuu-mori linked GraphQL", steps: ["Check linked GraphQL"]},
        {job: "jiyuu-mori linked parity", steps: [
          "CLI parity", "Smoke-test the linked candidate", "Report linked smoke result"
        ]},
        {job: "jiyuu-mori linked replay", steps: [
          "Verify replay harness against the pinned C reference",
          "Build the replay candidate and check home migration",
          "Public graph and tool replay"
        ]};
        . as $suite |
        any($run.jobs[]; . as $job |
          .name == ($suite.job + " / " + $arch) and .conclusion == "success"
          and all($suite.steps[]; . as $step |
            any($job.steps[]; .name == $step and .conclusion == "success")))
      )
    )) | .url
  '
```

The command prints the run URL on success and exits nonzero if the receipt
is missing a passing suite or the run metadata differs.

For paired cache benchmarks, use a fresh `cache_namespace` value on the
first manual dispatch. Repeat the dispatch on the identical head with that
same value. The namespace isolates the grammar archive, native compiler,
C reference, Cargo and Rust compiler caches from ordinary CI. Runner images
and dependency setup actions may still have their own pre-existing caches.

```sh
gh workflow run ci-test.yaml --ref "$tip_branch" \
  -f mori_both_arches=true -f cache_namespace="$benchmark_id"
```

## Path-Managed Labels

The table describes Jiyuu's [PR mappings](.github/labeler.yml). CI checks that
these names and path lists agree. Area labels use color `eab6cb`; zone labels
use `61afef`.

| Label | Description | Paths |
| --- | --- | --- |
| `A-ai` | Area: AI tooling, MCP servers, agent skills, and agent workflow tools | `mcp/**`, `mori/**`, `ai-skills/**`, `tmux-agent-watch/**` |
| `Z-mcp` | Zone: MCP servers and shared MCP support | `mcp/**` |
| `Z-mcp-discord` | Zone: Discord MCP server | `mcp/discord/**` |
| `Z-mcp-slack` | Zone: Slack MCP server | `mcp/slack/**` |
| `Z-mcp-telegram` | Zone: Telegram MCP server | `mcp/telegram/**` |
| `Z-mori` | Zone: Mori cross-repo code graph | `mori/**` |
| `Z-ai-skills` | Zone: Agent skills | `ai-skills/**` |
| `Z-tmux-agent-watch` | Zone: tmux agent observer | `tmux-agent-watch/**` |
| `Z-ci` | Zone: GitHub automation and Just recipes | `.github/**`, `scripts/github-labels/**`, `justfile`, `**/justfile`, `*.just`, `**/*.just` |

Files under `ts-pkg/tg-sai/**` belong to the separate Telegram CLI. They do not
match the MCP Telegram zone. Other tools such as `gh-rev` and `ctxcat` do not
acquire a new path mapping merely because an agent uses them.

The PR labeler adds and removes only the labels in its mapping as changed paths
evolve. Other labels retain their human or agent assignments. Maintain the live
label names, descriptions, and colors with `gh label create --force` when
changing this table; the PR workflow applies existing labels.

## Closing Issue Inheritance

After a PR merges, CI first synchronizes its path labels, then adds its eligible
classification labels to issues GitHub identifies as closed by that PR.
Eligible names match `^[A-Z]-.+$`, except `S-` status labels. This includes `A-`,
`Z-`, `M-`, and future uppercase families. Priority and ordinary lowercase labels
do not pass through.

Inheritance adds missing labels and never removes issue labels. It applies
only to closing issues in the same repository. Cross-repository references are
counted and skipped before reading their labels; their titles and URLs are not
logged. A mixed PR passes its classification labels to every same-repository
closing issue. Keep closing references specific enough for that behavior.

Preview or replay the operation from the repository root:

```sh
just github-labels --repo Unique-Divine/jiyuu --pr 123
just github-labels --repo Unique-Divine/jiyuu --pr 123 --run
```

The default command prints a sorted plan and exact argument arrays and JSON
stdin for the additive GitHub API calls. `--run` executes that plan only after
all discovery reads succeed. On a partial failure it exits nonzero and reports
completed and pending issues. Rerun discovery to reconcile an uncertain write.
The workflow's manual dispatch accepts a merged PR number for the same replay.

The privileged workflow reads default-branch code and configuration. It never
checks out a PR branch. Code and fixture tests run in a separate read-only PR
workflow. Automation uses the repository token, without a personal token.

## Issue Triage and Historical Backfill

Agents label issues using their actual scope, code paths, and linked changes.
Do not guess from a title containing "Telegram" or "AI." Historical paths may
have moved. Read every page of changed files before classifying a large PR.

For history, add classifications backed by the issue text or changed paths;
leave ambiguous items unchanged. Preserve status, priority, and existing
classifications. A mixed PR is evidence to inspect, not proof that every label
belongs on every linked historical issue. Private planning can reference public
work; public issues, PRs, and logs must not quote private ticket content.

Private and public repositories can share names such as `A-ai` for Projects
grouping without copying private text or granting cross-repository automation
access. Broader repository mappings remain explicit local decisions.
