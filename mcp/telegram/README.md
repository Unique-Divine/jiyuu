# Telegram MCP

<!-- mcp-name: io.github.unique-divine/telegram-mcp -->

Read and manage Telegram through an authenticated user account. This Python
server supports messages, chats, participants, folders and media over MCP stdio.
Every agent on the machine shares one daemon, which holds the login and the
connection to Telegram.

Modified by Unique Divine in 2026 for Jiyuu installation, connection recovery
and participant pagination. Original source and license: [IMPORT.json](IMPORT.json)
and [LICENSE](LICENSE).

## Install

Requirements: Linux, macOS, or WSL, and [uv](https://docs.astral.sh/uv/).
Native Windows is not supported, because the daemon uses a Unix socket.
Command `uvx` downloads the package, so there is no separate install step.
[Log in](#log-in), then [connect your MCP clients](#connect). To use a container
instead, see [Run in Docker](#run-in-docker).

The PyPI project is `uniquedivine-telegram-mcp`. Do not install the unrelated
PyPI project `telegram-mcp`. CI in
[Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu) builds and
publishes this package to PyPI from this directory when its version changes
on `main`. With suffix `@latest`, command `uvx` checks PyPI at each launch
and runs the newest release. Keep the suffix: plain
`uvx uniquedivine-telegram-mcp` reuses the version it cached first and never
updates.

### Log In

Create Telegram API credentials at <https://my.telegram.org/apps>. Then run
this command in a private terminal:

```sh
uvx uniquedivine-telegram-mcp@latest login --qr
```

The command asks for the API credentials, opens Telegram sign-in, and saves the
login as the encrypted profile `default`. Pass `--phone` instead of `--qr` to
sign in with a code. If a daemon is already running with this account, the
command restarts it.

The login is encrypted with [`encrypt-secrets`](https://github.com/Unique-Divine/jiyuu/tree/main/encrypt-secrets).
The command uses the copy on PATH, or downloads the matching Jiyuu release
binary, verifies its checksum, and caches it on first use.

To use another account, or several, see [Choose Accounts](#choose-accounts).

### Connect

Configure each MCP client to run `uvx uniquedivine-telegram-mcp@latest`. The
first client starts the daemon. Later clients use the same daemon and its
Telegram connection. All tools are available to every client, including tools
that send messages. Call `user_read()` to check the acting account before a write.

#### Claude Code

```sh
claude mcp add telegram -- uvx uniquedivine-telegram-mcp@latest
```

#### Codex

Add this entry to file `~/.codex/config.toml`:

```toml
[mcp_servers.telegram]
command = "uvx"
args = ["uniquedivine-telegram-mcp@latest"]
```

#### Cursor

Add this entry to file `~/.cursor/mcp.json`, or to file `.cursor/mcp.json` in
a project:

```json
{
  "mcpServers": {
    "telegram": {
      "command": "uvx",
      "args": ["uniquedivine-telegram-mcp@latest"]
    }
  }
}
```

### Update

With `@latest`, each new client runs the newest release. When a client finds an
older daemon that is idle, it asks the daemon to exit and starts its own
version. If a tool call is running, the client uses the older daemon and says
so, and a later client replaces it. An older client uses a newer daemon as it
is. Call the `mcp_info` tool to see the daemon's version.

To upgrade from a version before 3.1.0:

1. Close the agents that run it, or reconnect Telegram MCP in them. An older
   version can run one server per agent. That server holds the login, and new
   clients then fail with "Telegram authorization is already in use by another
   process on this machine".
2. If an older shared daemon is running, run
   `uvx uniquedivine-telegram-mcp@latest restart` once. Then reconnect Telegram
   MCP in the agents that still run an older version.

A client also does not replace these daemons. It uses them and tells the user
what to do:

- A daemon that systemd runs from an older package. The client restarts the unit
  once. If the same version comes back, upgrade the package that the unit runs.
- A daemon that another service manager runs. Upgrade and restart it there.
  Commands `restart` and `stop` refuse to touch it.
- A daemon with `TELEGRAM_*` proxy or device settings that the client does not
  have. Add them to the client's configuration.

A configuration copied from an older version of this README names an exact
version, such as `uniquedivine-telegram-mcp@2.0.3`, and keeps running that
version. Replace the version with `@latest` once, then restart. In Claude Code,
run `claude mcp remove telegram`, then rerun the `claude mcp add` command
above.

## Run in Docker

The image runs the daemon, and each MCP client attaches with `docker exec`.
From a checkout of [Jiyuu](https://github.com/Unique-Divine/jiyuu):

```sh
cd mcp/telegram
docker compose run --rm telegram telegram-mcp login
docker compose up -d
claude mcp add telegram -- docker exec -i -e CLAUDE_CODE_SESSION_ID telegram-mcp telegram-mcp
```

Other MCP clients use command `docker` with arguments
`exec -i telegram-mcp telegram-mcp`. Setting `-e CLAUDE_CODE_SESSION_ID` lets
`telegram-mcp logs --self` find the chat's calls. Codex doesn't need it. Do not attach a client with
`docker compose run`. That starts another container, which has no daemon.

If you start the container before you log in, it waits. Its log and any client
that attaches show the login command, and the daemon starts once the login is
saved. A revoked login does the same, so the container does not keep retrying
it against Telegram. To try the same login once more, run
`docker compose restart`. If the daemon ends for any other reason, Docker
restarts the container.

| Task | Command |
| --- | --- |
| Check the daemon | `docker exec telegram-mcp telegram-mcp status` |
| Read its log | `docker compose logs telegram` |
| [See recent calls](#see-what-happened-to-a-call) | `docker exec -e CLAUDE_CODE_SESSION_ID -e CODEX_THREAD_ID telegram-mcp telegram-mcp logs --self` |
| Log in again, or add an account | `docker exec -it telegram-mcp telegram-mcp login` |
| Restart | `docker compose restart` |
| Stop | `docker compose stop` |
| Update | `git pull`, then `docker compose up -d --build` |

- A login for an account that the running daemon serves restarts the container,
  which ends the login command with exit code 137. The login is already saved.
- Inside the container, `telegram-mcp restart` also restarts the container and
  ends with exit code 137. It kills a daemon that no longer answers.
  `telegram-mcp stop` refuses, because Docker would start the daemon again.
- The container does not check for new releases. `mcp_info` shows its version.
- A restart ends the attached clients. Reconnect them in your MCP client, such
  as with `/mcp` in Claude Code.
- `docker compose stop` can take up to 50 seconds, because the daemon lets
  running calls finish.

**The login.** Volume `telegram-mcp_login` holds the encrypted login together
with its key. Anyone who can read the volume can use the Telegram account. That
includes every user who can run Docker commands on the host. Command
`docker compose down` keeps the volume, and `docker compose down --volumes`
deletes it. The call history and the logs stay in the container and go away with
it.

**Accounts.** After you log in with `--profile work`, set
`TELEGRAM_STORED_ACCOUNTS=default,work` in `.env` and run `docker compose up -d`.
To give a client another current account, attach it with
`docker exec -i -e TELEGRAM_STORED_ACCOUNTS=work telegram-mcp telegram-mcp`.

**Settings.** Copy file `.env.example` to `.env` for accounts, a proxy, or a
device name. The container ignores `TELEGRAM_SESSION_*` settings from an older
version, so log in again and remove them. Put a value that contains `$` in single quotes, such as
`TELEGRAM_PROXY_PASSWORD='ab$cd'`, or Compose replaces part of it. Then run
`docker compose up -d`.

**Files.** The file tools see only the container's files. To share a folder,
mount it at the same path as on the host, because MCP clients send host paths.
Put this in file `docker-compose.override.yml`:

```yaml
services:
  telegram:
    command: ["serve-container", "/home/me/telegram-files"]
    volumes:
      - /home/me/telegram-files:/home/me/telegram-files
```

A client that sends MCP roots, such as Claude Code, can use the folder only when
it is open in that folder. The path in `command` applies to clients without
roots. The container runs as user ID 1000, which needs write access for
downloads.

## Install From Source

Requirements: Git, uv, and Python 3.13. The install guard in module
`telegram_mcp.install_guard` stays on. It refuses to start the server when a
registry install of the unrelated `telegram-mcp` distribution is in the same
environment.

```sh
git clone https://github.com/Unique-Divine/jiyuu.git
cd jiyuu
just --justfile mcp/telegram/justfile install
```

Without Just, run `uv sync --frozen --group dev` inside `mcp/telegram`.

## Configure an MCP Client From Source

Use an absolute checkout path:

```json
{
  "mcpServers": {
    "telegram-mcp": {
      "command": "uv",
      "args": ["--directory", "/absolute/path/to/jiyuu/mcp/telegram", "run", "telegram-mcp"]
    }
  }
}
```

## The Daemon

There is one daemon per user and `BOKU_HOME`. Clients reach it over the private
Unix socket `${BOKU_HOME:-$HOME/.boku}/telegram-mcp/run/mcp.sock`. The design is in
[docs/05-telegram-mcp-daemon.md](../../docs/05-telegram-mcp-daemon.md).

```sh
uvx uniquedivine-telegram-mcp@latest status
uvx uniquedivine-telegram-mcp@latest restart
uvx uniquedivine-telegram-mcp@latest stop
```

If the systemd user unit is installed, a client starts the daemon through
systemd. Otherwise, the client starts a detached process that logs to
`${BOKU_HOME:-$HOME/.boku}/telegram-mcp/logs/service.log`.

Commands `restart` and `stop` let running calls finish. They kill a daemon only
if it no longer answers. After `stop`, an agent that is still connected starts
the daemon again on its next request.

If the daemon stops while a client is connected, the client starts it again on
the next request. A tool call that was running may or may not have reached
Telegram. The client reports that its outcome is unknown and does not send it
again. Check Telegram before you retry. Neither mode of `message_wait` reports messages that arrive while the daemon
is down.

### Choose Accounts

The accounts belong to the daemon, and all clients share them. Pass a label to
save another account:

```sh
uvx uniquedivine-telegram-mcp@latest login --profile work
```

Then set `TELEGRAM_STORED_ACCOUNTS=work,personal` for the daemon. The daemon
takes it from the client that starts it, or from the systemd unit. A new daemon
keeps the accounts of the previous one. After command `stop`, or if there was
none, the default is account `default`.

To change the accounts of a running daemon, restart it with the new list:

```sh
TELEGRAM_STORED_ACCOUNTS=work,personal uvx uniquedivine-telegram-mcp@latest restart
```

For the systemd unit, run `telegram-mcp service install --accounts work,personal`
again, then `telegram-mcp restart`.

Each MCP connection has a current account: the first one in the client's own
`TELEGRAM_STORED_ACCOUNTS`, or the daemon's first account if the client sets none
or names one that is not loaded. A tool call uses the current account. To use
another one, pass `account: "personal"`. A call that names an account that is not
loaded fails and lists the loaded ones. Call `account_read(view="accounts")` without an account to list all profiles
and see which one is current.

Setting `TELEGRAM_SESSION_STRING` or `TELEGRAM_SESSION_NAME` in a client is
ignored once the account has an encrypted login. The client says so, and you can
remove it. Also remove `TELEGRAM_MCP_SHARED=1` from a client's configuration. It
starts the daemon itself instead of a client.

A profile name from another Telegram CLI is not automatically a label here.

### Daemon Settings

A detached daemon runs in its own directory and ignores most of the environment
of the client that starts it. It keeps settings `TELEGRAM_PROXY_*`,
`TELEGRAM_DEVICE_MODEL`, `TELEGRAM_SYSTEM_VERSION`, `TELEGRAM_APP_VERSION`, the
standard HTTP proxy and certificate variables, and `JIYUU_MCP_NO_UPDATE_CHECK`.
Any client can be the first, so give all clients the same settings, or install
the systemd unit and set them there. After a daemon with proxy or device
settings ends, a client that lacks them reports an error instead of starting one
without them. If you no longer need the settings, run command `stop` and
reconnect Telegram MCP in the agent.

For file tools, configure MCP roots in the client. To give the daemon fallback
roots, run it yourself with `telegram-mcp serve /path/to/root`.

### Install the systemd User Unit

Install a stable copy of the tool, then enable the unit:

```sh
uv tool install uniquedivine-telegram-mcp
telegram-mcp service install --accounts work,personal
```

Omit `--accounts` to use the `TELEGRAM_STORED_ACCOUNTS` environment variable or
the `default` profile. The installer enables `telegram-mcp.service` for future
user sessions. If a detached daemon is running, stop it before switching to
the unit. Start an MCP client to start the unit on demand. Use
`journalctl --user -u telegram-mcp.service` for its logs. On Linux hosts where
the daemon needs to run after logout, enable lingering for its user.

After `uv tool upgrade uniquedivine-telegram-mcp`, run `telegram-mcp restart`,
or let the next client from that release restart the unit.

## Moving to the 20 Tools

Review saved permissions before upgrading. A rule on an old name still applies
to that name alone. A block on `ban_user` leaves `member_manage(action="ban")`
available. A block on `member_manage` leaves the old name available to scripts.
An approval for a grouped tool can cover every action, including leaving a
chat through `chat_manage` or changing privacy through `account_edit`.

Discovery lists 20 tools. Existing scripts can still call the old names
directly and receive their original result formats. Some clients refresh
the list and warn after each call to an unlisted name, even when it succeeds.
Use the listed names to avoid those warnings.

`mcp_info()` takes no arguments and now rejects any that you pass.

| Task | Call |
| --- | --- |
| Check the daemon and acting account | `mcp_info()`, then `user_read()` |
| List chats and read members | `chat_list()`, `chat_read(view="members", chat_id=42)` |
| Search across chats or within one | `search(kind="messages", query="invoice")`, `message_read(chat_id=42, query="invoice")` |
| Read drafts or save one | `account_read(view="drafts")`, `chat_organize(action="save_draft", chat_id=42, text="Hi")` |
| Wait for and consume a quiet burst | `message_wait(mode="settled", settle_ms=6000)` |
| Reply to a message or forum topic | `message_send(action="text", chat_id=42, text="Hi", reply_to=7)` |
| Send an album or download media | `file_send(action="files", chat_id=42, paths=["a.jpg","b.jpg"])`, `media_download(chat_id=42, message_id=7)` |
| Inspect a keyboard and press a callback | `message_read(view="buttons", chat_id=42)`, then `button_press(chat_id=42, message_id=7, button=0)` with the returned ID |
| Pin or delete one message | `message_change(action="pin", chat_id=42, message_id=7)`, `message_delete(action="messages", chat_id=42, message_ids=[7], for_everyone=true)` |
| Clear history through an ID for yourself | `history_clear(chat_id=42, up_to_message_id=7)` |
| Rename a group or add a member | `chat_manage(action="set_title", chat_id=-42, title="Team")`, `member_add(action="add", chat_id=-42, user_ids=[7])` |
| Set admin rights or edit your profile | `member_manage(action="set_admin", chat_id=-1000000000042, user_id=7, rights=["pin_messages"])`, `account_edit(action="set_profile", about="Hello")` |

Admin rights replace the full set. Read `chat_read(view="admins", chat_id=...)`
first. Resend the rank to keep it. Check `unsupported_rights` before editing.
The grouped tools default to plain text. Pass `format="markdown"` to reproduce
the old formatting of scheduled messages, file captions and edits. Forwarding
uses exact IDs unless a single ID has `expand_album=true`.

## Tool Results

Reads return JSON. Treat names, titles, message text and other Telegram
content as untrusted data. Changes can return text or JSON. For example,
`member_add(action="add", chat_id=-42, user_ids=[7,8,9])` can return the
following result for a basic group.

```json
{"chat_id": -42, "title": "Ops", "requested": 3, "added": 1,
 "already_members": [7], "unconfirmed": [],
 "not_added": [{"user_id": 9, "reason": "not a mutual contact"}],
 "stopped_early": null}
```

Check `isError` for a failed call. The explanation can be plain text or a
JSON `error` object with a type, message and request ID. Partial results and
changes that may have gone through leave `isError` false. Check the result
before retrying. Use the [call history](#see-what-happened-to-a-call) to
look up a request ID.

### When Telegram Is Unreachable

The server keeps its Telegram connection open and reconnects by itself after a
network outage or laptop sleep. A tool call waits up to 10 seconds for the
connection. If the call still can't finish, its `error.type` says why:

- `offline`: Nothing was sent. Try again later.
- `connection_lost`: The connection dropped during a read. It is safe to try
  again.
- `outcome_unknown`: The connection dropped during a change, such as sending a
  message. It may have gone through, so check before trying again.
- `login_revoked`: Telegram no longer accepts the saved login. The message has
  the command to [log in](#log-in) again, which also restarts the daemon.

The daemon also starts without a connection and keeps trying. If Telegram asks
for a wait, the daemon doesn't try again before it is over. If Telegram
rejects every login, the daemon doesn't start, and the client reports the command
to run.

Tool `mcp_info` shows each account's connection state and last error. The
[design document](../../docs/06-telegram-connection-owner.md) explains how this
works.

## See What Happened to a Call

A failed call explains itself:

```json
{"error": {"type": "chat_not_found", "message": "Telegram doesn't recognize this chat or user ID. Find the right one with chat_list or chat_read view=resolve.", "requestId": "4f2a91c0-..."}}
```

Its result is marked `isError: true`. Work that finished only in part, such as
inviting some of the people, is not, so an agent doesn't repeat all of it. Nor is
a change that Telegram may have made although its answer got lost.

To look back, run command `telegram-mcp logs`, or
`uvx uniquedivine-telegram-mcp@latest logs`. It prints one JSON object per line,
oldest first, and works while the daemon is stopped.

| Question | Command |
| --- | --- |
| What just happened in this agent chat? | `telegram-mcp logs --self -n 5` |
| Is it only this chat, or every one? | `telegram-mcp logs --since 15m` |
| What did another chat do? | `telegram-mcp logs --agent ID` |
| What happened to one call? | `telegram-mcp logs --id 4f2a91c0` |

To see whether a tool keeps failing:

```sh
telegram-mcp logs --tool chat_read --since 7d |
  jq -c 'select(.event == "call" and .outcome != "completed")'
```

- `--self` works in Claude Code and Codex, which give each chat an ID that its
  shell can read. `--agent` takes that ID: a Claude Code session ID or a Codex
  thread ID.
- After `/clear`, Claude Code's shell has a new ID but its Telegram client keeps
  the old one, so `--self` finds nothing. Tool `mcp_info` returns the client's ID
  as `callHistory.agentId`, for use with `--agent`.
- Other MCP clients get a random ID each time they start. `mcp_info` shows it.
- A call that failed also has `code`, the library's `errorClass`, the places in
  the code (`where`), and its requests to Telegram (`telegram`).
- Lines with `"event": "connection"` show when an account lost or regained its
  connection to Telegram. They are always included, except with `--id`.
- Outcome `unfinished` means that the call is still running or was cut off.

The daemon's own log is separate. It has warnings and start problems. Command
`telegram-mcp status` shows where to find both.

### What the History Holds

The files are in `$BOKU_HOME/telegram-mcp/logs`, or `~/.boku/telegram-mcp/logs`
if `BOKU_HOME` is unset. They are named by UTC day, such as
`mcp-2027-01-31.jsonl`. The daemon keeps up to 30 days and 100 MiB. Messages,
search text and error text stay out of the history. For grouped calls,
`action` records the selected action, view, kind or wait mode. Other arguments
stay out of the history.

Versions before 3.3.0 also wrote `mcp_errors.log` in that directory, which did
hold tool inputs. The daemon deletes it 30 days after its last entry. You can
delete it sooner. Old lines in the daemon's own log can hold inputs too.

History is diagnostic. Queue pressure and disk failures can lose records.
The next successful write reports known gaps. A process crash can leave a
call without an end record or drop queued records. A missing record cannot
establish whether Telegram performed an operation.

## Page Through Chats and History

Call `chat_list(type="user", limit=50, cursor="start")`. Save the
`results` and `next_cursor` together. Pass that cursor unchanged with the
same account and filters until it is null. The limit of 1 to 100 counts
dialogs before filtering, so even an empty page can have a next cursor.
Each cursor continues one Telethon iterator, keeping its buffered dialogs,
dates, message IDs and input peers together. Use it once. Each account
keeps up to eight active scans. After a restart, eviction or lost response,
`cursor_expired` means to restart at `"start"` and deduplicate by chat ID.

For each chat, call `message_read(chat_id=..., limit=100)`. Pass `next_cursor`
as `cursor` until it is null. The boundary message is excluded. The default
order is newest first. To walk forward, supply `since` and `order="oldest"`
without a query. To jump by page, pass `page` alone with the same limit.
Page 5 with a limit of 20 skips 80 matching messages. Save progress only on success
and honor Telegram's wait time before retrying. A chat can move toward the
front during a scan, so refresh from the beginning on the next pass.

## Develop and Troubleshoot

```sh
just install
just test
just test-docker
just check
just typecheck
just typecheck-test
just typecheck-report /tmp/telegram-types
just run
```

Run these commands from `mcp/telegram`. Tests use a fake Telegram account and do
not contact Telegram. `test-docker` needs Docker. `check` validates Python syntax and formatting.

Both Python projects pin Astral ty 0.0.100 in their uv development groups.
The checker targets the declared Python 3.10 minimum; CI executes under
uv-managed Python 3.13. `typecheck` checks all owned Python files, tests, and
shared reporting helpers. Errors and warnings both fail the check. From the repository
root, `just python-typecheck` runs both projects even if the first reports errors.

`typecheck-report OUTPUT_DIR enforce` runs the blocking CI check and writes
native `diagnostics.txt`, typed `report.json`, and `summary.md`. The JSON report
records the raw checker status and whether enforcement is enabled. Artifacts
still upload when findings fail CI. Configuration errors, missing tools, failed
uv setup, crashes, and unexpected exits fail in either mode. Unaffected project
jobs complete successfully.

Omit the final mode argument, or pass `report`, to collect findings without
failing on diagnostic exit 1. This report-only mode is for investigation. Local
`typecheck` and CI fail on findings. No diagnostic suppressions are configured.
See [the diagnostic triage record](TYPECHECK.md) for the historical baseline,
contract repairs, and Python 3.10 verification.

Offline audit fixtures replay anonymized successful `get_me` and `get_messages`
text through the current handlers with synthetic clients. Their original MCP
envelopes are schema-checked separately; the running live source revision was
unverified. Synthetic RPC cases exercise Telethon's mapper, recorded cooldowns,
unrecorded formatter warnings, peer flood, and unknown errors. They induce no
live errors and do not establish Telegram's server-side rate-limit scope.

Optional tool inputs with `None` defaults advertise nullable schemas. Tool names,
required inputs, and defaults remain unchanged. Collection and single-message
reads use checked Telethon result variants, including missing-ID placeholders
and story reply headers.

GIF searches query the `gif` inline bot and return integer IDs only for results
with Telegram document metadata. External web results are skipped. Sending an ID
uses the full document metadata from a recent search on the same account. The
process retains up to 100 documents per account and releases metadata when the
client is discarded. Search again after a restart, eviction, or expired file
reference. Sending never retries automatically.

Profile and account lookups wait for the connection and stop after 30 seconds.
A missing or revoked login fails with the `login` command that fixes it. If
Telegram asks for a wait during login, `error.message` says how long.

To find out why a call failed, see [See What Happened to a Call](#see-what-happened-to-a-call).
Send failures can be ambiguous: inspect the chat before retrying a write.

Issues and changes are maintained in
[Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu/issues), under
`mcp/telegram`. Upstream provenance is retained for future comparisons; imports
do not imply an upstream security review. The version continues from upstream
2.0.1. Table `[tool.jiyuu.upstream]` in file `pyproject.toml` records that
baseline.

## Migrate Legacy Telegram MCP Credentials

When a selected encrypted profile is missing, the published MCP imports an
existing session string inherited from its launcher, including named sessions.
It verifies the Telegram authorization before storing the profile. Run
`uvx uniquedivine-telegram-mcp@latest --doctor` to check the helper and profiles.
Use the explicit migrator below to clean up saved client settings or import
from an old file.

Before applying the migration, update the Telegram MCP command you will
restart to 2.0.6 or later. For a pinned `uvx` command, change its package
version while the existing credentials are still in place. The migrator
rewrites credential settings and leaves the launcher command as configured.

Run `telegram-mcp-migrate` on a POSIX host under the same user and with the same
`BOKU_HOME` setting that runs Telegram MCP. The preview lists inherited
Telegram credential variable names, counts the planned changes, and leaves
files and profiles untouched. Supply paths to the command and keep credential
values out of your shell arguments and support logs.

```sh
telegram-mcp-migrate --env-file /path/to/.env
telegram-mcp-migrate --mcp-config /path/to/config.toml --server telegram
```

The command accepts a dotenv file, a named local server entry in Codex TOML
or Cursor or Claude Desktop JSON, or both for the same launch. Each selected
file receives the combined account list. Use `--session default=/path/to/legacy.session`
for an unlabeled Telethon SQLite session, or replace `default` with the account
label for a suffixed session setting. Add `--cwd` with the old launch directory
if the legacy session setting is a relative path.

The migration command uses the same helper lookup as setup. Stop clients using
the selected Telegram authorizations. Rerun the preview command with `--apply`.
The command checks each legacy authorization with Telegram, saves the human
account profile in `${BOKU_HOME:-$HOME/.boku}/telegram-mcp/secrets`, and verifies
the encrypted readback. It then replaces the migrated assignments with
`TELEGRAM_STORED_ACCOUNTS`. Run the same command again to resume after an
interruption. Keep the store and its key across upgrades.

Pass `--remove-session-files` with `--apply` to unlink the explicitly selected
SQLite files and their sidecars after verification. If you leave the files in
place on the first run, you can pass the same session selections on a later
run to remove them. The command leaves proxy and 2FA settings in place.
Remove any inherited credential assignments from their shell or service
configuration before restarting the MCP host.

Migration removes the selected plaintext copies. Previously shared session
strings and old backups may still contain a usable Telegram authorization.
Revoke an exposed session in Telegram and enroll a fresh session.

## Share an account with tg-sai

The local broker lets Telegram MCP and a managed fill worker use the same
Telethon connection. It is opt-in and currently requires Linux Unix sockets.
The ordinary MCP entrypoint can use the same encrypted profiles.

1. Supply one
   existing Telethon profile through a private stdin pipe to
   `python -m telegram_mcp.session_store PROFILE`. The profile object has
   `apiId`, `apiHash`, `sessionString`, and numeric `userId` fields. The
   importer checks the Telegram user ID before saving the entry.
2. Stop other processes using that saved authorization. Run
   `telegram-mcp serve` as a supervised process with
   `TELEGRAM_STORED_ACCOUNTS=PROFILE` and `TELEGRAM_BROKER=1`.
   Separate multiple profile names with commas. For local MCP clients, use
   `telegram-mcp`.
   Broker mode permits ordinary MCP writes. A direct invite takes one
   user at a time and shares the worker's add journal and hold checks. An
   invite needs a current Deal Desk action cap for that account. If the
   previous outcome is unknown, the tool checks membership before allowing
   any further action on that target. Group creation, joins, and batch
   invites stay gated. Admin grants require an existing member.
3. Point the managed worker at
   `${BOKU_HOME:-$HOME/.boku}/telegram-mcp/run/broker-v1.sock`. The socket
   accepts the local user's UID. For a worker on another host, forward that
   Unix socket through SSH. Use the host that already holds the session.

The encrypted entries and their key live under `telegram-mcp/secrets/`.
Keep that directory across reinstalls. MCP logs go to `telegram-mcp/logs/`
and the socket, lock files, and fill journal go to `telegram-mcp/run/`.
The daemon keeps the broker and Telegram clients alive across MCP client
disconnects. A lock applies on the host
running the Telegram connection and within the selected BOKU_HOME. The designated custody
account remains on its dedicated service.

For staging, use a separate `BOKU_HOME` and set `SAI_STAGING_BOT_ID`,
`SAI_STAGING_BOT_USERNAME`, `SAI_STAGING_CUSTODY_ID`, and
`SAI_STAGING_OWNER_ID` to the Deal Desk staging identities. Select only
the staging owner's profile. The process checks these pins before opening
Telegram and rejects a store already marked for production.
