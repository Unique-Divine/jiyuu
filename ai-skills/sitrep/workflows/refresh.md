# Refresh ongoing work

1. Check the actual base since divergence for changed APIs, invariants,
   ownership and moved paths. If the design no longer fits, describe the
   smallest credible rewrite and stop before pushing. If verification alone
   remains, perform that check and reassess the verdict.
   If the goal is complete, switch to [retirement](retire.md). If scope,
   ownership or remote state is uncertain, stop before making changes.
2. Follow the repository's update strategy. Preserve existing PRs and
   stack order. If the project requires merging the base into the branch,
   do that instead of rebasing. Never rewrite a shared branch or refresh a
   lower stack member in isolation. Skip updates when already current.
3. For an owned standalone PR, fetch the exact base and head. Verify the
   head repository and branch against the push remote. Record the remote
   head SHA as `old_head`, the fetched base SHA as `new_base` and their
   merge base as `old_base`. Investigate unexpected commits or divergence
   before proceeding. Isolate dirty work in a disposable worktree at the
   verified head. Leave user edits and unpublished commits intact.
4. For the default rebase path, run these commands in that clean checkout.

   ```sh
   git rebase "$new_base"
   git range-diff "$old_base..$old_head" "$new_base..HEAD"
   ```

5. Inspect the comparison and run focused tests. Stop on unexplained
   changes, unresolved conflicts or failed checks. Push a verified rebase
   with the original lease. Use a normal push for a merge update.

   ```sh
   git push --force-with-lease="refs/heads/$branch:$old_head" "$remote" "HEAD:refs/heads/$branch"
   ```

6. On lease failure, inspect the new work. Never retry with a blind force
   push. Verify the resulting PR head and report CI and reviews for that
   commit. Flag any local checkout left behind by an isolated refresh.
7. Merge when the repository's merge guidelines allow it, then check
   whether the work is done.

With no PR, refresh a clean, owned local task branch against its fetched
base and keep it local. Leave dirty edits, protected branches and unrelated
checkouts alone. Never publish a new PR as part of a sitrep.
