# Close This Chat

After **DONE** or **DROP**, close the finished chat automatically. Check the
whole conversation for unfinished assignments, requests, child work, or
failed cleanup. If any remain, report them and stay open. **CONTINUE** and
report-only requests always leave the chat open.

Give the user the result, proof, cleanup, and anything preserved **before**
starting closure. Save the handoff first. Say closure is starting. Only a
verified receipt establishes that it finished.

## Herdr With Codex or Claude

Check `HERDR_ENV=1` and match the provider and native UUID in
`herdr agent get "$HERDR_PANE_ID"` to this conversation. Use the caller's
pane even when another tab has focus. Stay open if identity is uncertain.

Set `skill` to the absolute directory containing this skill's `SKILL.md`.
Run the [helper](../scripts/close_chat.py) as the last tool call. Replace
the example fields with the actual outcome. Supply a short title and a
summary including cleanup. Add `--remaining` for unfinished work and repeat
`--evidence` for links or commit IDs. Omit secrets, prompts and draft text.

```bash
python3 "$skill/scripts/close_chat.py" DONE --repo "$repo" \
  --title "Parallel Bun tests" --summary "Verified coverage and removed the test pane." \
  --evidence "$commit"
```

Use DROP for obsolete work. CONTINUE writes progress and leaves the chat
open. Report-only requests skip the helper entirely.

The helper prints a private receipt path under `~/.boku/sitrep/receipts/`
or `$BOKU_HOME/sitrep/receipts/`. Linux, Python 3.10+, Herdr and a user
systemd service manager support shutdown. Without the optional Boku CLI,
read the JSONL receipt directly. A launch proves only that closure started.

### Check What Happened

The detached worker waits for the original turn and checks the input box.
It sends Ctrl+D to Codex or `/exit` and Enter to Claude. It waits for the
provider to exit and checks the original shell for jobs and unsent input.
Only then can it exit the shell and verify that the pane disappeared.

On a hold, inspect the receipt. Leave drafts and uncertain prompts alone.
Never close a tab, kill a process or retry blindly. With Boku installed,
use `ud boku sitrep list --held` and `ud boku sitrep show ID`. After the user
clears a draft, retry with `ud boku sitrep close ID` from a different pane.
Use `--force` only when the user explicitly authorizes discarding input in
that specific held chat. Resume restores saved conversation history only.

### Another Chat

Only with explicit permission for a specific finished chat, verify the
target using `herdr agent get`. Add `--pane "$pane" --chat "$provider:$uuid"`
to the same command. Add `--interrupt` only with permission for that exact
turn. After ten seconds the helper can send one Ctrl+C if the original turn
is still working with an empty prompt. Never interrupt yourself. Check the
receipt and sibling panes after exit.

## Other Clients

Use `t3_thread_organize` with `settle` in T3 Code. Elsewhere use the
client's supported action for the calling conversation. Check affected
descendants before archiving. If the client refuses or no action exists,
report that the conversation remains open. Preserve the completed work.
