# Verify the outcome

Recover the user's goal, latest corrections and acceptance criteria from
the thread or handoff. List each independent task. Identify the actual
worktree and target branch. A chat can start in a different repository.

For each PR, record its URL and role in the task (owned, dependency,
review only or replacement). Use explicit links, creation records and
branch history. A mention, shared checkout or watch alone proves no
ownership. Check every member of a stack and its final destination.

From the task checkout, inspect local edits and current evidence. Skip the
fetch in read-only mode and inspect the current target through GitHub.

```sh
git status --short --branch
git fetch origin
gh pr view "$pr_url" --json url,state,mergedAt,mergeCommit,baseRefName,headRefName,headRefOid,reviewDecision,statusCheckRollup
```

Compare the current target with the original problem. Check for a revert,
partial landing, a replacement implementation or a change in design.
Use the relevant test, artifact or live verification for the requested
outcome. Include deployment only when the goal requires it. For a review
task, the review itself may be the complete deliverable.

- **DONE** means the requested result is verifiably present. Link the
  evidence for every required part. A merged stack member, green checks
  or a closed issue alone cannot prove completion.
- **DROP** means clear evidence shows the work is obsolete or superseded.
  For an open replacement, compare scope, progress and reviews before
  handing off. If another change already delivered the goal, use DONE.
- **CONTINUE** means some part still matters or evidence is incomplete.
  Name the gap. If offline, identify the snapshot and mark remote facts
  unknown. Defer changes that depend on missing evidence.

For mixed results, show each outcome and keep the thread active while any
task needs attention. Change only work whose scope and ownership are clear.
