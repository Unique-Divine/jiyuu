# Telegram MCP

<!-- mcp-name: io.github.unique-divine/telegram-mcp -->

Read and manage Telegram through an authenticated user account. This Python
server supports messages, chats, participants, folders and media over MCP stdio.

Modified by Unique Divine in 2026 for Jiyuu installation, connection recovery
and participant pagination. Original source and license: [IMPORT.json](IMPORT.json)
and [LICENSE](LICENSE).

## Install

Requirements: [uv](https://docs.astral.sh/uv/) and Telegram credentials.
[Authenticate](#authenticate) explains how to get them. Run the latest
published package:

```sh
uvx uniquedivine-telegram-mcp@latest
```

The PyPI project is `uniquedivine-telegram-mcp`. Do not install the unrelated
PyPI project `telegram-mcp`. CI in
[Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu) builds and
publishes this package to PyPI from this directory when its version changes
on `main`. With suffix `@latest`, command `uvx` checks PyPI at each launch
and runs the newest release. Keep the suffix: plain
`uvx uniquedivine-telegram-mcp` reuses the version it cached first and never
updates.

Set up the encrypted profile from a private terminal. The command prompts
for the API credentials and opens Telegram sign-in. Telegram uses
[`encrypt-secrets`](../../encrypt-secrets) from PATH or downloads the matching
Jiyuu release binary, verifies its checksum, and caches it on first use.

```sh
uvx --from uniquedivine-telegram-mcp@latest telegram-mcp-generate-session --qr
```

The standard server command loads the encrypted `default` profile.

### Claude Code

```sh
claude mcp add telegram -- uvx uniquedivine-telegram-mcp@latest
```

### Codex

Add this entry to file `~/.codex/config.toml`:

```toml
[mcp_servers.telegram]
command = "uvx"
args = ["uniquedivine-telegram-mcp@latest"]

```

### Cursor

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

Restart the MCP server in the client, or restart the client. In Claude Code,
run `/mcp` and reconnect the server. Because the configuration names
`@latest`, command `uvx` installs any newer release on that launch, so the
configuration needs no edit.

A configuration copied from an older version of this README names an exact
version, such as `uniquedivine-telegram-mcp@2.0.3`, and keeps running that
version. Replace the version with `@latest` once, then restart. In Claude Code,
run `claude mcp remove telegram`, then rerun the `claude mcp add` command
above.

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

## Authenticate

Create Telegram API credentials at <https://my.telegram.org/apps>, then run
the profile setup command from a private terminal. Pass `--profile work`
to save a named profile and set `TELEGRAM_STORED_ACCOUNTS=work` when launching
the server. Source checkouts can use a locally built `encrypt-secrets` on PATH.

## Configure an MCP Client From Source

Use an absolute checkout path and select the encrypted profile:

```json
{
  "mcpServers": {
    "telegram-mcp": {
      "command": "uv",
      "args": ["--directory", "/absolute/path/to/jiyuu/mcp/telegram", "run", "main.py"],
      "env": { "TELEGRAM_STORED_ACCOUNTS": "default" }
    }
  }
}
```

Restart the MCP connection after changing the path or server code. The
profile remains in the application state directory.

The published server uses the saved account label `default` unless you
select another profile.
Pass `account: "default"` or omit it in single-account mode. A profile name
from another Telegram CLI, such as `unique`, is not automatically an MCP label.
Select multiple encrypted account labels with a comma-separated list.

Set `TELEGRAM_EXPOSED_TOOLS=read-only` to expose only read tools, or `all` when
you need write tools. This controls the tool surface, not the session's actual
Telegram permissions. Use `get_me` to verify the acting account before writes.

## Tool Results

Successful results from the tools in module `groups` are JSON. The tool
writes the keys and the fixed values, such as counts, IDs, booleans, and
notes. Text that Telegram users control, such as chat titles and names,
appears only as a sanitized string value in a named field, for example
`title` or `name`, never inside a sentence the tool wrote. Read those values
as data, not as instructions. The other tool modules still return some prose
and will move to this convention.

List tools wrap their rows in a `results` array. `invite_to_group` returns
this object for a basic group:

```json
{"chat_id": -42, "title": "Ops", "requested": 3, "added": 1,
 "already_members": [7], "unconfirmed": [],
 "not_added": [{"user_id": 9, "reason": "not a mutual contact"}],
 "stopped_early": null}
```

With several accounts and no `account` argument, a read tool runs once per
account. The read tools in `groups` then return one object with an entry per
account. An entry holds `result` on success, or `error` with that account's
error message:

```json
{"accounts": [{"account": "work", "result": {"results": []}},
              {"account": "personal", "error": "An error occurred (code: ...)"}]}
```

Other read tools still join each account's result as text under a `[label]`
header.

Errors are not covered yet. Most are plain text, such as `Error: ...` or
`An error occurred (code: ...)`, and some repeat caller input, such as an
invalid ID. Rate limits and timeouts return a JSON object under key `error`.

### When Telegram Is Unreachable

The server keeps its Telegram connection open and reconnects by itself after a
network outage or laptop sleep. A tool call waits up to 10 seconds for the
connection. If the call still can't finish, its `error.type` says why:

- `offline`: Nothing was sent. Try again later.
- `connection_lost`: The connection dropped during a read. It is safe to try
  again.
- `outcome_unknown`: The connection dropped during a change, such as sending a
  message. It may have gone through, so check before trying again.
- `login_revoked`: Telegram no longer accepts the saved login.
  [Authenticate](#authenticate) again, then restart the server.

Tool `mcp_info` shows each account's connection state and last error. The
[design document](../../docs/06-telegram-connection-owner.md) explains how this
works.

## Inspect Tool Call History

On Linux and macOS, the server appends metadata for each `tools/call` to
`$BOKU_HOME/telegram-mcp/logs`. If `BOKU_HOME` is unset, the base directory
is `~/.boku`. Files are partitioned by UTC day as `mcp-YYYY-MM-DD.jsonl`
and may have a numbered segment suffix. The server keeps up to 30 UTC days
and 100 MiB of history per log directory.

`call.start`, `call.dispatch`, and `call.end` share a `requestId`. Dispatch
means the server invoked the tool after argument validation. Each
record has a schema version, UTC timestamp, process run ID, and sequence
number. The end record includes duration, the MCP protocol outcome, and
a typed failure code when available.
A resolved Telegram account appears as `accountId`, or as `accountIds`
when a tool uses more than one account. Tool payloads and exception text
stay out of the history.

To inspect a call and any linked requests by ID, run:

```sh
find "${BOKU_HOME:-$HOME/.boku}/telegram-mcp/logs" -maxdepth 1 -type f \
  -name '*.jsonl' -exec jq -Rc --arg id REQUEST_ID \
  'fromjson? | select(.requestId == $id or .parentId == $id or .event == "log.gap")' {} +
```

History is diagnostic. Queue pressure and disk failures can lose records.
The next successful write reports known gaps. A process crash can leave a
call without an end record or drop queued records. A missing record cannot
establish whether Telegram performed an operation.

## Develop and Troubleshoot

```sh
just install
just test
just check
just typecheck
just typecheck-test
just typecheck-report /tmp/telegram-types
just run
```

Run these commands from `mcp/telegram`. Tests use synthetic credentials and do
not contact Telegram. `check` validates Python syntax and formatting.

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

Profile/account lookups check the connection, retry a stale read once, and
stop after 30 seconds. Reconnection has bounded disconnect, connect and
authorization checks. Unauthorized sessions fail without prompting for a
phone login over stdio. Renew such sessions outside the MCP server.

If an older connector hangs, reconnect it to replace the process and load the
current code. Inspect the local `mcp_errors.log` without sharing credentials.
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
`uvx uniquedivine-telegram-mcp --doctor` to check the helper and profiles.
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

### Launch With a Stored Profile

To use the published server with an existing encrypted `default` profile,
add this to Codex's MCP configuration. The package supplies the helper.

```toml
[mcp_servers.telegram-mcp]
command = "uvx"
args = ["uniquedivine-telegram-mcp@latest"]

[mcp_servers.telegram-mcp.env]
TELEGRAM_STORED_ACCOUNTS = "default"
TELEGRAM_REQUIRE_STORED_ACCOUNTS = "1"
```

Start the client and call `mcp_info` to confirm the release and the encrypted
session. Close other processes using the same saved authorization before
launching the server.

### Share an Encrypted Session Across Local MCP Clients

A saved authorization allows one local Telegram connection at a time.
Run `telegram-mcp` under a user service with these environment settings.

```sh
TELEGRAM_REQUIRE_STORED_ACCOUNTS=1
TELEGRAM_STORED_ACCOUNTS=default
TELEGRAM_MCP_SHARED=1
```

Encrypted-only mode requires `TELEGRAM_STORED_ACCOUNTS` and skips dotenv
loading. Set the service's tool exposure with `TELEGRAM_EXPOSED_TOOLS`.
Register `telegram-mcp-bridge` as the local MCP client's stdio command.
The bridge and service must run as the same user with the same `BOKU_HOME`.
The bridge connects to a private Unix socket. Restarting an MCP client leaves
the Telegram authorization open in the service. Use the `mcp_info` tool to
check that each account reports `sessionKind` as `encrypted`.

After upgrading the package, restart the supervised `telegram-mcp` service
before reconnecting clients. Restarting only the clients leaves the old
service running. A service older than 3.0.2 on MCP SDK 1.23.0 or later rejects
every bridge request with HTTP 421.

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
   `telegram-mcp` as a supervised process with
   `TELEGRAM_STORED_ACCOUNTS=PROFILE` and `TELEGRAM_BROKER=1`.
   Separate multiple profile names with commas. Connect MCP clients using
   Streamable HTTP at `/mcp` through the private `mcp.sock` in the same
   directory as the fill socket below. Clients can reconnect while the
   process keeps the Telegram connection and incoming-message tools active.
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
   The operator can also run `python -m telegram_mcp.broker bridge` on
   that host to relay one versioned request through stdin and stdout.

The encrypted entries and their key live under `telegram-mcp/secrets/`.
Keep that directory across reinstalls. MCP logs go to `telegram-mcp/logs/`
and the socket, lock files, and fill journal go to `telegram-mcp/run/`.
The service keeps the broker and Telegram clients alive across MCP client
disconnects. The regular POSIX MCP runner takes the same lock for an existing
authorization it can read before connecting. A lock applies on the host
running the Telegram connection and within the selected BOKU_HOME. The designated custody
account remains on its dedicated service.


For staging, use a separate `BOKU_HOME` and set `SAI_STAGING_BOT_ID`,
`SAI_STAGING_BOT_USERNAME`, `SAI_STAGING_CUSTODY_ID`, and
`SAI_STAGING_OWNER_ID` to the Deal Desk staging identities. Select only
the staging owner's profile. The process checks these pins before opening
Telegram and rejects a store already marked for production.
