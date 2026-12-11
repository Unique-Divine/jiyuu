# Architecture Decision Records

Keep architecture decision records (ADRs) in Git beside the spec or epic that
owns the decision. Follow the repository's numbering convention, use the next
available number, and link the record from the owning README. Keep an existing
numbered filename when adding ADR structure to a spec. Use the repository-relative
path to identify a record in Mori because numbers can repeat across directories.

## Write the Record

Use an H1 title and the H2 headings `Status`, `Context`, `Decision`, and
`Consequences`. Add `Considered Options` when the alternatives help explain the
choice. Put the chosen rule in the first paragraph under `Decision`. Mori uses
that section for the ADR node's excerpt, then falls back to `Decision Outcome`
or `Context`. The other sections remain visible as Markdown section nodes.

For example, use this structure in `spec/11-retain-test-logs.md`.

```markdown
# Retain Node Logs for Integration Tests

## Status

Accepted

## Context

When CI cancels a test job, the job summary can omit the last messages from
the node under test.

## Decision

Write each node's logs to a separate JSON Lines file during the test and upload
the files when the CI runner can execute artifact collection.

## Consequences

Developers can inspect the messages emitted before a timeout when artifact
collection runs. CI stores one additional log file per node.
```

Use one status word on its own line under `## Status`.

- `Draft` means the record is still being written.
- `Proposed` means the decision is open for review.
- `Accepted` means the decision is settled.
- `Implemented` means the work covered by the decision has landed.
- `Rejected` means reviewers declined the proposal.
- `Abandoned` means the proposal was withdrawn.
- `Deprecated` means the decision is being phased out.
- `Superseded` means another record replaced the decision.

Mori reports an unrecognized status as `unknown`. If an accepted decision
replaces an older one, mark the old record `Superseded` and keep it in Git. Add
a relative reference in the new record, such as
`Supersedes: [ADR-10](10-stream-test-logs.md)`. Mori creates a `SUPERSEDES` edge
from the new record to the old one.

## Check How Mori Classifies the File

- An explicit filename prefix such as `adr-06-` qualifies by itself.
- In conventional directories such as `adr/`, `adrs/`, `decisions/`, and
  `decision-records/`, either a recognized filename ID or ADR structure qualifies.
- Elsewhere, a plain numbered or dated filename qualifies when it has a status
  and a recognized ADR heading, such as `Context` or `Decision`. The word `ADR`
  in the title alone is insufficient.

Mori reads the status from YAML frontmatter, a `Status:` header field, or a
`## Status` section, in that order. For an ADR that is also an Epics+ epic, Mori
maps a single-line `status: active` to `accepted` and `status: done` to
`implemented`. If the epic state differs from the decision status, put the epic
state on an indented YAML line and keep the ADR status under `## Status`. Verify
the epic state in Epics+ and the decision status in Mori.

```yaml
status:
  inactive
```

## Verify the Index

1. Refresh the repository index using [Setup](setup.md#index-a-repo). For a
   linked Git worktree, pass its path to `index_repository` and use
   `--index-worktree true` if worktree indexing is disabled.
2. Find the project in `list_projects` by its `root_path`. Use the returned
   project name in `index_status` and the commands below.
3. Run the query and coverage check for the record. Substitute the project name
   and repository-relative file path in both commands.

   ```sh
   mori cli query_graph --project PROJECT_NAME \
     --query 'MATCH (a:ADR) WHERE a.file_path = "spec/11-retain-test-logs.md" RETURN a.name, a.file_path, a.status'

   mori cli check_index_coverage --project PROJECT_NAME \
     --paths '["spec/11-retain-test-logs.md"]'
   ```

Check the returned ID, path, status, and freshness. If the `ADR` row is missing,
check which worktree Mori indexed, whether the file was excluded, and whether
its filename and structure qualify. If the status is unexpected, check for a
higher-priority status field. The index result field `adr_present` refers to the
project-level document managed by `manage_adr`. Query the `ADR` label to verify
records stored in repository files.
