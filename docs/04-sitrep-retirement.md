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
process start times. A submitted follow-up changes the turn. Unsent text
can be discarded once the agent has considered the full user request and
decided to retire the chat. Explicit requests to keep the chat open win.

The worker checks for unrelated jobs and protects the last workspace pane.
It calls `herdr pane close` for the verified pane. This removes the need to
recognize a composer, type an exit command or parse the shell prompt.
`ai-skills/sitrep/scripts/close_chat.py::verify_closed` records success only
after both original processes and the pane disappear. A hold preserves the
reason. `ai-skills/sitrep/scripts/close_chat.py::retry` rechecks the original
target and turn.

`ai-skills/sitrep/scripts/history.py::resume` checks the provider's saved
session and launch directory. If Herdr omits a resumed Codex ID, an open
transcript can confirm recovery. Automated Codex retirement still requires
Herdr's native ID.

AGY 1.6.4 can omit the ID even on a fresh chat. It closes idle databases
while keeping a presence lock open. `ai-skills/sitrep/scripts/history.py::agy_ids`
checks which lock the foreground process actually holds. The helper requires
one UUID, agreement with any Herdr ID and a matching `cascade_id` in the
saved database. Recovery uses `agy --conversation UUID`.

## Consequences

A handoff cannot restore unsent text. Keep receipts and provider data on
the originating machine. The recorded state describes the last attempt.
Herdr lacks an atomic check-and-close operation, so a turn could start
between the final identity check and pane removal.

After a harness upgrade, run `uvx pytest -q` in `ai-skills/sitrep/scripts`.
Use disposable Herdr panes for Codex, Claude and AGY. Leave test text unsent
and retire a completed task. Check that the sibling pane remains, the receipt
shows closure and resume restores the same UUID. Verify a submitted follow-up
blocks an old retirement request.
