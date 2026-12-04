# Review a Local Branch

Use this workflow when the review target is an exact local branch, whether or
not a pull request exists yet.

## Draft Branch Without a PR

For a request such as "Use gh-rev to review my `feature/cache` worktree":

1. Identify the checkout, repository slug (`owner__repo`), branch, and intended
   base from Git and the user's context. Do not assume `main` if repository
   instructions or branch metadata establish another base.
2. Use the intended worktree as the command directory, or select it with
   `gh-rev -C /absolute/path/to/checkout`. The CLI discovers the repository;
   explicit registration is available for migration or offline workflows.
3. Resolve the review range and ledger with explicit local authority:

   ```bash
   gh-rev open owner__repo --branch feature/cache --base main --head local
   ```

4. Read the returned `context_path` and every prior review. Read the linked
   issue or durable design notes before judging whether the implementation
   matches its intent.
5. Use the `gh-pr-review` skill to review the exact `base_sha...head_sha`
   reported by the CLI, including surrounding code and focused tests. Do not
   review an ambient worktree `HEAD` when it differs from the named branch.
6. When the findings are final, allocate the matching revision:

   ```bash
   gh-rev next owner__repo --branch feature/cache --head local --label initial
   ```

7. Fill the returned `review_path`. Remove the placeholder finding, write each
   real finding with the exact marker described in `SKILL.md`, and include the
   recommendation from the `gh-pr-review` skill.
8. Verify the artifact and scanner result:

   ```bash
   gh-rev status owner__repo --branch feature/cache
   gh-rev status todo owner__repo --branch feature/cache
   ```

If `next` refuses because the base or head moved after `open`, do not force the
old analysis into a new snapshot. Re-open the branch, inspect the new diff, and
adjust the review before allocating.

## Local Work Beyond a Published PR

From the intended checkout, select `--head local` to review unpublished
commits. When the request also includes staged, unstaged, or untracked changes,
use `--head worktree` for both commands:

```bash
gh-rev open --head worktree
gh-rev next --head worktree --label initial
```

Inspect the committed range, then use `git diff --cached`, `git diff`, and the
untracked manifest to review the working changes before allocating. Reopen and
review again if allocation reports changed evidence. Record the local authority
and any divergence in `## Scope`. Use the explicit `--pr` selector when the
user wants the code currently visible to GitHub reviewers.

Do not create a PR merely to use the ledger. Branch histories are intentionally
useful for draft and private work and can be adopted by `gh-rev sync` later.
