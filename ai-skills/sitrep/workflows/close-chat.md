# Close This Chat

After **DONE** or **DROP**, close the finished chat automatically. Check the
whole conversation for unfinished assignments, requests, child work, or
failed cleanup. If any remain, report them and stay open. **CONTINUE** and
report-only requests always leave the chat open.

Give the user the result, proof, cleanup, and anything preserved **before**
starting closure. Save the handoff first. Say closure is starting. Only a
verified receipt establishes that it finished.

## Herdr With Codex or Claude

Use the bundled [shutdown helper](../scripts/close_chat.py) as the last
tool call. It exits the agent and the shell, preserving the conversation
for resume. Archiving changes the conversation list separately. Codex can
reject self-archival even when graceful exit works.

1. Check that `HERDR_ENV=1`. Read `herdr agent get "$HERDR_PANE_ID"` and
   match the native session to this chat. Use the caller's pane even if
   another tab has focus. If the ID is missing or ambiguous, stay open.
2. Set `skill` to the absolute directory containing this skill's `SKILL.md`.
   Run one command with the actual verdict. On this workstation:

   ```bash
   skill="$HOME/boku/priv-skills/sitrep"
   python3 "$skill/scripts/close_chat.py" DONE
   ```

   For obsolete work replace `DONE` with `DROP`. The command prints a local
   receipt path under `~/.local/state/sitrep/` and starts a detached user
   service. It needs Linux, Python 3.10+, Herdr, and a user systemd manager.
3. Finish the turn immediately. Waiting for your own pane to disappear
   keeps the agent busy. If launch failed, report the error and stay open.

### What the Helper Does

1. Save the native resume ID, Herdr server, workspace, tab, pane, terminal,
   and original agent and shell process identities. Wait for the turn to
   finish and verify the empty input box.
   Herdr omits `interactive_ready` for shell launches. Verify the foreground
   process and the visible prompt even when that field is absent.
2. Send `/exit` and Enter to the agent. If Codex still displays exactly
   `/exit` in its input box, verify the same recipient and send one more
   Enter. Wait for the original agent process to exit.
3. Check that the original shell alone is in the foreground, no other
   jobs remain in its session, and the empty shell prompt is stable.
   Send `exit` and Enter to the shell. Verify both shell exit and pane
   disappearance. A tab disappears when its last pane closes.
4. Record `closed` or a hold reason. A changed target, draft, unsupported
   prompt, or timeout leaves the remaining session alone. Check the receipt
   and current pane before retrying. Never paste both commands together,
   kill the process, or close a whole tab to bypass a hold.

### Another Chat

Only when explicitly authorized to close a specific finished chat, match
its current pane and exact provider ID using `herdr agent get`. Pass both
to the helper. Use the same local Herdr server.

```bash
python3 "$skill/scripts/close_chat.py" DONE --pane "$pane" --chat "$provider:$uuid"
```

Add `--interrupt` only with permission to interrupt that specific turn.
After ten seconds, the helper sends Ctrl+C once if the original turn is
still running and the input box is empty. It waits for the turn to stop
before sending `/exit`. A changed turn or draft stops closure. Never
interrupt yourself.
Read the printed receipt after the target exits and check sibling panes.

## Other Clients

Use `t3_thread_organize` with `settle` in T3 Code. Elsewhere use the
client's supported action for the calling conversation. Check affected
descendants before archiving. If the client refuses or no action exists,
report that the conversation remains open. Preserve the completed work.
