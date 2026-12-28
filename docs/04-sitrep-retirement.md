# Save the Sitrep Handoff Before Closing a Chat

## Status

Accepted

## Context

A finished Codex chat stayed open after the status line replaced the word
`Context` with a brain icon. The shutdown helper treated that label as proof
that the prompt was empty. Herdr can identify a session and detect a redraw,
but it cannot tell us whether a user has typed an unsent message.

A verdict answers whether the work is finished. A separate receipt answers
whether the terminal closed. We need both answers even after the pane is gone.

## Decision

[The Sitrep workflow](../ai-skills/sitrep/workflows/close-chat.md) records
the verdict, summary, evidence, remaining work and native session ID before
requesting shutdown. `ai-skills/sitrep/scripts/history.py::write` flushes a
private JSONL receipt to disk. Each attempt gets its own file. A local index
can group those files by provider and UUID. Only the provider stores the
conversation. A resume cannot restore text that was never sent.

`ai-skills/sitrep/scripts/close_chat.py::retire` waits for the original turn
to finish. It checks the server, terminal, session, foreground process and
process start times. `ai-skills/sitrep/scripts/close_chat.py::check_composer`
looks for the dim Codex placeholder or the empty Claude prompt between rules.
A narrow terminal can clip the placeholder. Colors and footer text can vary.

Codex receives one Ctrl+D with Herdr's terminal, session and revision guards.
Claude receives `/exit` and Enter after a second screen check. Only an empty,
stable shell prompt with no other jobs permits shell exit. The helper records
success after both processes and the pane disappear.

A hold preserves the reason. A person can explicitly discard a draft on a
held, idle session. `ai-skills/sitrep/scripts/close_chat.py::retry` rechecks
the original turn and target. Force skips the composer check and closes one
pane. It cannot override a changed target, a busy agent or another shell job.

`ai-skills/sitrep/scripts/history.py::resume` checks the native transcript
metadata and launch directory. When Herdr omits a resumed Codex ID, the
original transcript open in the launched process can confirm recovery.
That evidence alone never authorizes automated terminal input.

## Consequences

Keep the receipts and provider transcripts on the originating machine.
Missing transcripts leave a readable handoff. Treat the latest recorded
state as historical evidence. The user may have closed or reopened the chat
elsewhere. Claude input, shell exit and forced pane removal have a small
race between checking the target and acting because those operations lack
an atomic revision guard.

After a harness upgrade, run `uvx pytest -q` in `ai-skills/sitrep/scripts`.
Use disposable Herdr panes for both providers. Record a finished task with a
draft, confirm the hold, clear the test draft, then retry. Check that the
sibling pane remains, the receipt shows both exits, and resume restores the
same UUID. Repeat with a narrow pane and a custom status line.
