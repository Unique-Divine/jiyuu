---
name: sitrep
description: Catch up on an existing task, thread, branch or PR. A sitrep or catch-up request automatically refreshes ongoing work or retires finished or obsolete work. Closes the chat when the work is done. Otherwise leaves a short summary of how to continue or what to decide.
license: MIT
---

# Sitrep

SITREP is military shorthand for *situation report*. In 15 seconds the reader
should know whether this work still matters, what changed and what comes next.

“Sitrep” and “catch me up” request automatic maintenance of this thread's
work. That includes refreshing and pushing its branch, closing obsolete PRs
and issues, posting a handoff, cleaning up resources and settling the thread
where supported. Follow repository rules and narrower user instructions.

When appropriate and in line with merge guidelines, refreshing could mean
merging a PR, seeking out a review, or auditing the correctness or thoroughness
of work.

Read the whole request first. Honor instructions such as “keep this open”
or “finish this other task first.” DONE and DROP normally close the chat
and discard any text still in the input box. This is okay and preferred. If work
is done and the chat should be over, then [retire](workflows/retire.md) and
[close it](workflows/close-chat.md). A submitted follow-up counts as work to
evaluate.

Discussing the skill doesn't invoke it.

## Choose the Workflow

1. Always [verify the outcome](workflows/verify.md). Show the state of each
   relevant PR and give one verdict for the requested goal.
2. For **CONTINUE**, [refresh the work](workflows/refresh.md) automatically.
   In local Herdr, [save a progress handoff](workflows/close-chat.md).
   Keep the thread open. End with what's left and the next step, or the
   exact decision needed. Make it clear to someone who has forgotten this
   chat.
3. For **DONE** or **DROP**, [retire the work](workflows/retire.md)
   automatically. Finish with [chat closure](workflows/close-chat.md). In
   Herdr, use the bundled helper to save the handoff, close the verified
   Codex, Claude or AGY pane and confirm removal.

## Give a Short Report

Lead with the verdict and the reason in one sentence. Link the evidence.
Show each PR's role, state, current CI and review status when relevant.
Distinguish what you did from what remains. Give up to three blockers and
one concrete next step, or say that nothing remains. Report settlement
separately from the outcome. Skip the commit log.

Adapted from Theo Browne's [Tstack catch-up skill](https://github.com/t3dotgg/tstack/blob/b4260d887cf22bd26617cdf86847138577d46414/skills/catch-up/SKILL.md)
under the [MIT license](LICENSE).
