# Name and Describe Open Chats

Use this workflow when the user asks to audit, clean up, or rename open Herdr
chats, panes, or tabs so the interface reflects what each conversation is
doing. By default, rename tabs, panes, and unreferenced agents in place without
moving, splitting, closing, or focusing panes. When the user also wants one or
two chats per tab for a phone, run [Prepare Tabs for Mobile](mobile-layout.md)
first and then apply these naming rules.

Perform the environment variable `HERDR_ENV=1` check in [SKILL.md](SKILL.md)
before reading or changing a live Herdr session.

## How Herdr Resolves Chat Labels

Agent CLIs often leave misleading titles in long-lived panes:

- Claude Code and Codex set API field `terminal_title_stripped` from the
  opening prompt and keep that title after the conversation shifts to another
  topic.
- Antigravity CLI `agy` leaves the shell title in place, such as
  `user@host:~/repo`.
- An explicit `agent.name` assigned at launch overrides
  `terminal_title_stripped` even after follow-up prompts change the task.

Herdr's pickers and overlays resolve display text in a fixed order:

- **The Go to agent and Go to overlays.** Herdr checks API field `pane.label`
  first, then API field `agent.name`, API field `title`, API field
  `terminal_title_stripped`, and finally the detected agent kind.
- **Multi-pane tabs in Go to agent.** Each row renders as
  `<tab> · <pane-name> · <index>` when the tab has a custom or non-numeric
  label.
- **Single-pane tabs in Go to agent.** Herdr renders `pane.label` or
  `agent.name` directly when either field is set, falling back to a custom
  `tab.label` and then `terminal_title_stripped`.
- **Plugin `herdr-jiyuu`.** The tab editor on `prefix+t` and the pane picker
  prefer `pane.label` first and truncate pane descriptions past 44 characters.

## Read Active Topics Before Renaming

1. **Snapshot live metadata first.** List workspaces, tabs, panes, and agents
   through commands `herdr workspace list`, `herdr tab list`, `herdr pane list`,
   and `herdr agent list`. Save the combined JSON to a temporary scratch file
   so previous labels can be restored on request. When saved SSH profiles are
   online in `herdr machine list --json`, include those machines with prefix
   `herdr --machine <label>` if the user asked to clean up the full picker.
   Leave shared or third-party remote machines untouched unless the user names
   them.
2. **Judge each chat by its latest turns.** Compare the opening request with
   the latest two or three user messages and the latest assistant response:
   - On the local machine, match API field `agent_session.value` to the local
     transcript file when present under `~/.claude/projects/`,
     `~/.codex/sessions/`, or `~/.gemini/antigravity-cli/brain/`. Extract user
     prompts and assistant text only. Do not print environment variables,
     tokens, or raw tool outputs.
   - When no local transcript matches, or when inspecting a remote machine,
     read recent terminal lines with command
     `herdr pane read <pane-id> --source recent-unwrapped --lines 45`.
   - Do not send prompts, keystrokes, or focus changes to any pane during
     discovery.
   - When many chats are open, you may pass the pane inventory to a read-only
     subagent to summarize each pane's active topic and lifecycle status before
     applying renames from the main session.

## Choose the Right Rename Command

- **Pane description.** Set API field `pane.label` with command
  `herdr pane rename <pane-id> "<description>"`. Write a specific plain-English
  phrase of 44 characters or fewer that names the active work, target system,
  or pull request, such as `"Block archive HTTP byte-range reads"` or
  `"Clean up Sai Web Firebase branch previews"`. Omit the tab prefix from
  `pane.label`, because multi-pane tabs prepend the tab label automatically.
  For auxiliary shell panes that hold an active prompt or reference view, a
  short label such as `"Shell: homebox sudo firewall prompt"` clarifies why the
  pane is open. Use `herdr pane rename <pane-id> --clear` to remove a manual
  label.
- **Agent address.** Set API field `agent.name` with command
  `herdr agent rename <pane-id> <slug>`, matching `[a-z][a-z0-9_-]{0,31}` and
  unique on that server. Scripts, orchestrators, and sibling agents can target
  a pane by `agent.name`. Search repository scripts and active orchestration
  state before replacing an existing `agent.name`. In automated worker
  workspaces or when any caller references the slug, leave `agent.name`
  unchanged and set `pane.label` for human readability. On unreferenced
  interactive chats, assign or refresh a two-to-four-word slug when CLI
  addressing is helpful.
- **Tab label.** Set API field `tab.label` with command
  `herdr tab rename <tab-id> 0-<suffix>`. On the numbered Herdr fork, a
  single-digit prefix such as `0-<suffix>` displays the tab's live position,
  including two-digit positions such as 10 or 12. A fixed two-digit prefix in
  the stored label stays literal and goes stale if tabs move. Keep `<suffix>`
  to 18 characters or fewer, updating it when the chats inside that tab have
  drifted away from the old theme.

## Verify Layout and Report

Re-run commands `herdr tab list`, `herdr pane list`, and `herdr agent list`
after applying updates. Confirm that workspace counts, tab counts, pane IDs,
running agents, and the focused pane match the pre-rename snapshot.

Report the updates as a concise bulleted list rather than a wide Markdown
table. Highlight drifted or previously blank chats by pairing the updated
description with the old label, note any blocked chats waiting on user input,
and mention any remote or shared machines left untouched.
