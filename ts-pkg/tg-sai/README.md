# tg-sai

CLI for Sai's Telegram operations: audit chats, move chats into the custody
account, run the custody worker that creates deal chats, and inspect what
every Telegram call did. `RUNBOOK.md` covers operator setup, profiles, and the
VM worker in depth.

## Install

Requires [Bun](https://bun.sh) 1.2 or newer.

```bash
bunx @uniquedivine/tg-sai@latest --help   # run without installing
bun add -g @uniquedivine/tg-sai@latest    # or install the `tg-sai` command
tg-sai profile add --name me --login --qr --interactive
```

Any command or command group run without arguments prints its help, for
example `tg-sai events` or `tg-sai holds`.

Command `bunx` with tag `@latest` checks npm at each run and uses the newest
release. To update an installed `tg-sai` command, rerun
`bun add -g @uniquedivine/tg-sai@latest`. `tg-sai --version` shows what's
installed.

For agents setting this up:

- Profiles and state live in `~/.tg-sai`, outside the package, so upgrading
  keeps them.
- Log in once with `tg-sai profile add --name <name> --login --qr`. If a scan
  works but the code expires while Telegram moves the login to your home data
  center, the command shows a fresh code; scan it.
- Select an account with `--profile <name>`. A named profile wins over
  `TELEGRAM_*` environment variables, which apply only when no profile is
  named.
- `tg-sai health` checks the runtime without contacting Telegram.

Releases publish from this repo's CI to npm with provenance, from
[`ci-test.yaml`](https://github.com/Unique-Divine/jiyuu/blob/main/.github/workflows/ci-test.yaml),
job `publish-tg-sai`: merging a version bump to `main` publishes it. Source
and issues: [Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu).

## Move Chats to the Custody Account

`ops sai-bootstrap` makes the Sai custody account,
[@SaiTeam_AI](https://t.me/SaiTeam_AI) (user 8274304175), the owner of chats
you own and adds [@SaiTeam_bot](https://t.me/SaiTeam_bot) as admin. It is a
dry run until you add `--run`:

```bash
tg-sai ops sai-bootstrap --file chats.txt          # plan only
tg-sai ops sai-bootstrap --file chats.txt --run    # apply
```

`chats.txt` holds one chat ID per line. Ownership transfer needs your Telegram
2FA password, which the saved profile keeps in a `pass` entry. `--target-user`
picks a different owner.

## Telegram Rate Limits

Telegram does not report an account's limits ahead of time. It answers an
over-limit request with a wait (`FLOOD_WAIT`), which can grow to hours if
requests keep coming. tg-sai saves waits on adding members and creating
chats, plus any other wait too long to sleep through, in
`~/.tg-sai/state.db`. No tg-sai process sends a held request until the wait
ends, including after a restart or upgrade.

- A command blocked by a saved wait sends nothing, exits with code 75, and
  prints when to retry.
- `ops sai-bootstrap` stops the batch at the first long wait instead of
  failing every remaining chat.
- The custody worker leaves held chat requests queued. Requesters see
  "Queued … starts automatically around <time UTC>" in `/chatstatus`.

Inspect or extend saved waits with `tg-sai holds`. `set` and `clear` are dry
runs until you add `--run`; `set` can only lengthen a wait, and clearing an
active one needs `--force`:

```bash
tg-sai holds list
tg-sai holds set --account 8274304175 --group invite --wait-s 3600 --run
```

While a wait is active, avoid adding members from the custody account in the
Telegram app: it can extend the wait, and tg-sai cannot see app actions.
Limits are per account, so your own account is unaffected.

### Background Members

The worker sets up a new chat with the requester, the required admins, and
the bot, then marks it ready. Optional members (team defaults and extras)
wait in the `background_add` table of `state.db`, and each gets the chat's
shared approval link in the ready receipt. The worker adds one queued member
at a time, only on a tick with no setup job runnable or waiting and no
invite hold:

| Variable | Default | Meaning |
| --- | --- | --- |
| `TG_SAI_BACKGROUND_GAP_MS` | `1200000` (20 min) | Gap between adds, ±30 % |
| `TG_SAI_BACKGROUND_DAILY_MAX` | `10` | Daily cap on member adds; `0` stops background adds |

A privacy refusal ends the row as `privacy` with no new link; the member
joins through the shared link, and the refusal does not count toward the
daily cap. The cap counts every member add the custody account made this
UTC day, setup adds included: background adds stop once that total reaches
it. The worker reports holds, adds today (the same total), and the queue to
Deal Desk (`chat-setups custody-status`) when they change and every 5
minutes.

## Logs

tg-sai writes no log files. Each run records its Telegram calls, retries,
flood waits, and app log rows in `~/.tg-sai/telemetry.db`. Read them with
`tg-sai events`:

```bash
tg-sai events runs                      # recent commands and worker runs
tg-sai events show <run_id|job_id|request_id>
tg-sai events floods                    # waits Telegram returned
tg-sai events logs --since 24h --level warn
```

Successful custody reports appear as `custody status sent` rows in
`tg-sai events logs --subsystem worker --json`. Attribute `observedAtMs`
is the report's observation time. Attribute `heartbeat` marks an unchanged
report, and attribute `changed` names the sections that differ from the
previous successful report.

Stored rows keep ids, counts, and error codes, never passwords, sessions,
phone numbers, usernames, or message text. `TG_SAI_TELEMETRY=off` turns off
`telemetry.db` only; saved waits still apply. `TG_SAI_DIR` moves both files
out of `~/.tg-sai`.

## Development

```bash
bun install
just validate       # lint, tests, typecheck, npm dry run
uv sync --frozen --group dev
just py-test
just py-typecheck
just py-typecheck-report /tmp/tg-sai-python-types
bun main.ts --help  # run from source
```

Tests use a throwaway `TG_SAI_DIR`. Publish with `just publish`.

The Python checks pin ty 0.0.100, target Python 3.10, and include the session
generator, its tests, and shared reporting helpers. CI uses managed Python 3.13.
`py-typecheck` fails on errors and warnings. CI uses
`py-typecheck-report OUTPUT_DIR enforce`, which retains diagnostics and summaries
while failing on findings. Omit `enforce`, or pass `report`, for an investigative
report-only run. Setup, configuration, and checker failures remain fatal in
both modes. Session authentication uses explicit async Telethon calls; the CLI
still runs synchronously and disconnects on success or failure. See [Telegram MCP development](../../mcp/telegram/README.md#develop-and-troubleshoot)
for report artifacts and repository-wide commands.
