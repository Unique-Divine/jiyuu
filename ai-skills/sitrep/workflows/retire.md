# Retire finished or obsolete work

1. For DONE, link proof of the delivered result. For DROP, link the change
   that made the work unnecessary. Recheck scope, ownership and live state
   before closing this task's remaining redundant PRs and resolved or
   obsolete issues. Give a one-line reason. Leave shared issues open while
   a replacement is pending. Never close another person's PR.
2. If handing off to an open replacement, comment there once with the
   closed PR link and ask the author to notify the requester if the
   replacement falls through. Use `leaving-pr-comments` where installed
   or follow project guidelines.
   Check existing comments before retrying. Verify each close and comment.
3. Stop only resources this task started. Verify a PID against its command
   and start identity, or use the recorded watcher, tunnel, temporary
   database or branch ID. Preserve shared resources, unpublished work and
   user edits. Never match by port or process name alone.
4. Cancel only this chat's subscriptions for the retired work. Keep other
   subscribers and the shared worker intact. With the shared CI watch
   prototype, run `python3 watch.py show ID` in its directory. Match the
   registration to this chat, repository, PR and head before running
   `python3 watch.py cancel ID` for a pending watch or deferred wakeup.
   Verify the result with `python3 watch.py show ID`. In T3 Code use
   `unwatch_pull_request` for watched PRs.
5. Leave a durable receipt with the verdict, evidence and cleanup results.
   Follow [Close this chat](close-chat.md) as the final step.
