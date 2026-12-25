---
name: sitrep
description: Give a short situation report on an existing thread, task, branch, or pull request. Use for “sitrep”, “catch me up”, “catch up on this PR”, or “where were we?” when the user wants to recover context and decide what to do next.
license: MIT
---

# Sitrep

**SITREP** is military shorthand for *situation report*. The name fits the
goal here. In 15 seconds, the reader should know what changed, whether the
work still matters, and what to do next.

A request for a report alone leaves the work untouched. Carry out any
follow-through the user has authorized, including standing instructions
for this task. Never merge as part of a sitrep or close a teammate's PR.

## Decide Whether the Work Still Matters

Recover the goal and the user's latest corrections from the thread or
handoff. Identify the checkout, branch, target, and related PR or issue.
Check for uncommitted work. Fetch the latest refs when online and compare
the current default branch and intended base with the original problem.

- Did the PR merge or close? If it closed, does the problem still exist?
- Has another change fixed the problem, removed the affected code, or
  changed the design enough to make this approach obsolete?
- Is someone else further along? Check their implementation and review
  status before recommending a handoff.
- Is the remaining impact worth the user's attention?

Check live CI and reviews against the current PR head. When offline, name
the local snapshot and mark remote facts as unverified. For work without
a PR, use the relevant artifacts and checks.

Recommend **DROP** only with clear evidence. Choose **CONTINUE** when the
goal still matters or the decision is close.

## Drop

Lead with the reason and link the change or replacement that supports it.
Identify any remaining cleanup. For authorized actions only:

1. Close this thread's obsolete PRs and issues with a short reason. Leave
   the shared issue open if a teammate's replacement PR is still open.
2. When handing off, link the closed PR on the replacement and ask the
   author to notify the user if the replacement falls through.
3. Stop only resources this task started. Verify a recorded process ID
   against its command, or use the exact task, watcher, branch, or database
   identifier. Preserve shared data and user edits.
4. Stop the PR watch and settle the thread if the client supports it and
   all requested actions succeeded. Report anything still open.

## Continue

Check for changed APIs, invariants, ownership, and moved paths since the
branch diverged. A clean rebase can still restore obsolete behavior.
If the goal survives but the design no longer fits, explain the smallest
rewrite and stop before pushing.

When asked to refresh the branch, follow repository and stack rules. For
a standalone rebase, record the old PR head and base, isolate dirty work
in a disposable worktree, compare the old and new ranges with
`git range-diff`, and run focused checks. If authorized to rewrite the
remote branch, pin `--force-with-lease` to the recorded remote head. With
no PR, keep the refresh local. Leave the thread open.

## Report

Give the recommendation first. Keep the recap short enough to scan.

- **Goal** — One sentence on the problem and why it matters.
- **Status** — Link the PR, issue, or working file. Include what changed,
  relevant CI and review results, and any actions actually taken.
- **Remaining work** — Up to three concrete blockers or outstanding tasks.
- **Next step** — One action or decision. If nothing remains, say so.

Adapted from Theo Browne's [Tstack catch-up skill](https://github.com/t3dotgg/tstack/blob/b4260d887cf22bd26617cdf86847138577d46414/skills/catch-up/SKILL.md)
under the [MIT license](LICENSE).
