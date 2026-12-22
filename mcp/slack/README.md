# Slack MCP

Read Slack channels, DMs, threads, and search results through your own
browser session. Send, edit, or delete your messages when you ask, and
attach local files. The server needs no Slack app and no admin approval.

Maintained by [Unique Divine](https://uniquedivine.com) in
the [Unique-Divine/jiyuu repo](https://github.com/Unique-Divine/jiyuu).

## Install

On macOS or Linux, install [Bun](https://bun.sh) 1.4.3 or newer and sign in
at <https://app.slack.com>. On macOS, leave Slack open in Chrome so the setup
wizard can read the session. On Linux, the wizard prompts for the token and
cookie. See [Manual Extraction](docs/SETUP.md#manual-extraction) for where to
find them.

For a fresh install, run setup once on each machine. If you're upgrading,
see [Migrate an Existing Login](#migrate-an-existing-login).

```sh
bunx @uniquedivine/mcp-slack@latest --setup
```

The wizard verifies your Slack sign-in and saves the session in a local
encrypted profile using [`encrypt-secrets`](../../encrypt-secrets). Slack MCP
resolves the helper automatically. Your client config only needs the launch
command below.

Configure your client with `@latest` so `bunx` picks up new releases when the
client reconnects. After connecting, call `slack_health_check` to verify the Slack
user and workspace.

### Claude Code

```sh
claude mcp add slack -- bunx @uniquedivine/mcp-slack@latest
```

### Codex

Add this entry to file `~/.codex/config.toml`:

```toml
[mcp_servers.slack]
command = "bunx"
args = ["@uniquedivine/mcp-slack@latest"]
```

### Cursor

Add this entry to file `~/.cursor/mcp.json`, or to file `.cursor/mcp.json` in
a project:

```json
{
  "mcpServers": {
    "slack": {
      "command": "bunx",
      "args": ["@uniquedivine/mcp-slack@latest"]
    }
  }
}
```

### Update

Reconnect Slack MCP in your client to pick up the latest release. In
Claude Code, run `/mcp` and reconnect the server. Updates reuse your encrypted
profile. Tool `mcp_info` reports the running version and profile availability.

If your config pins a version, replace it with `@latest` once. In Claude Code,
run `claude mcp remove slack`, then rerun the `claude mcp add` command above.

### Migrate an Existing Login

If the encrypted profile is missing at startup, Slack MCP checks the launch
environment and `~/.slack-mcp-tokens.json`. It verifies the login with Slack
before writing the encrypted profile. It reads back the profile before removing
an unchanged legacy token file. Use `--doctor` to see which sources are present and
`--migrate --from file` or `--migrate --from environment` if they disagree.
On macOS, `--migrate --from keychain` reads the previous Slack MCP Keychain
items on request. Remove credentials from your client launcher after migration.

## Shared Slack Service

[ADR 01](../../docs/01-slack-shared-service.md) explains why chats share one Slack service per machine.

The plain `slack-mcp` command starts the shared service on first use. Each MCP
client has its own protocol session and edit-guard cache. The client can
tighten the edit and delete age limit using `SLACK_MCP_EDIT_DELETE_MAX_AGE_HOURS`.
The service applies the lower limit. An on-demand detached service starts with
the 168-hour service default. The service holds the Slack login, background
token checks, user cache, and write log. When Slack rate-limits a request, any
backoff applies to that call. The run directory is private and the service
listens only on its Unix socket.

The socket is at `${BOKU_HOME:-~/.boku}/slack-mcp/run/mcp.sock`. Tool
`mcp_info` reports the mode, socket path, service PID, and service and client
versions. A client reconnects on its next call after a service restart. If a
connection drops during a write, check Slack before retrying the write. When a
launcher supplies legacy credentials, the client checks for an encrypted
profile and runs startup migration if it is missing, even if the service is
already running.

Set up the encrypted profile with `slack-mcp --setup` before enabling a
systemd user unit on Linux. If your existing credentials are set only by the
MCP launcher, run
`slack-mcp --migrate --from environment` with those settings first. The user
unit starts independently of the launcher and reads the encrypted profile.
Tool `mcp_info` reports when the service cannot find a usable profile.

```sh
bunx @uniquedivine/mcp-slack@latest service install
```

User lingering keeps the unit available after the last logout. The installer
checks that setting and reports when it is off. To check or enable it, use
`loginctl show-user "$USER" --property=Linger` or `loginctl enable-linger "$USER"`.
If the user manager cannot start an enabled unit, clients try detached startup.

Use `journalctl --user -u slack-mcp.service` for unit logs. The detached
service writes to `service.log` beside the socket. A newer client drains the
older service and starts the new version after active calls finish. If the
drain takes more than 30 seconds, the older service resumes accepting calls.
The bridge drops canceled requests that are still queued. It treats a lost
reply to an already dispatched write as an unknown outcome.

Use `slack-mcp serve` to run the shared service in the foreground. Use
`slack-mcp --standalone` for one stdio server per client. Both commands
offer the full local tool list, including uploads and the `_unsafe` tools.

## Tools

The table lists 28 Slack tools. The stdio server also lists tools
`slack_admin_delete_message` and `mcp_info`.
[docs/API.md](docs/API.md) documents parameters, results, and errors.

| Group | Tools |
|-------|-------|
| Session | `slack_health_check`, `slack_token_status`, `slack_refresh_tokens` |
| Read | `slack_list_conversations`, `slack_conversations_history`, `slack_get_full_conversation`, `slack_get_thread`, `slack_search_messages`, `slack_conversations_unreads`, `slack_users_info`, `slack_list_users`, `slack_users_search` |
| Write | `slack_upload_file`, `slack_send_message`, `slack_update_message`, `slack_update_message_unsafe`, `slack_delete_message`, `slack_delete_message_unsafe`, `slack_add_reaction`, `slack_remove_reaction`, `slack_conversations_mark` |
| Activity inbox | `slack_activity_feed`, `slack_activity_action` |
| Workflow profiles | `slack_workflow_save`, `slack_workflows` |
| Hosted only | `slack_smart_search`, `slack_catch_me_up`, `slack_triage` |

The three hosted-only tools call nothing locally and return error
`tool_requires_hosted`.

### Attach Files

Call tool `slack_upload_file` with an absolute path and supply `alt_text` for
images. Give it a `channel_id` to post the file as its own message, or omit
the channel and pass the returned ID to `slack_send_message` or
`slack_update_message` in the `file_ids` array.

An edit that supplies `file_ids` replaces the message's file list. Include
the IDs of files you want to keep. Omit `text` to keep the current message
text and blocks. Pass the current text as `expected_text` for the edit
guard. Local file uploads are available through stdio.

### Edit and Delete

Tools `slack_update_message` and `slack_delete_message` act only on your own
messages. Before each write, the tool checks that:

- the signed-in user wrote the message;
- argument `expected_text` matches the message's current text;
- the message is no older than 7 days.

Environment variable `SLACK_MCP_EDIT_DELETE_MAX_AGE_HOURS` changes the window
from its default of 168 hours. Tools `slack_update_message_unsafe` and
`slack_delete_message_unsafe` skip only the age check, for cleanup of older
messages that you ask for by name. Keep both off your client's auto-allow list
so that you confirm each call.

The stdio server lists the `_unsafe` tools. The HTTP server
(`bun src/cli.ts http`) hides them unless environment variable
`SLACK_MCP_ENABLE_UNSAFE_TOOLS` is `true`, because HTTP clients may not prompt
before a call.

The local stdio server includes tool `slack_admin_delete_message` for workspace
admins. It previews one message identified by workspace, channel, timestamp,
and expected author. To target a reply, pass its timestamp in `timestamp` and
its parent's timestamp in `thread_ts`. Omit `thread_ts` for a top-level message
with no replies. Review the text, blocks, attachments, and files in the preview.
Pass the same target and its SHA-256 fingerprint as `expected_sha256` with
`apply: true`. The tool checks workspace admin authority and the target again
before deleting, then reads back the result. The tool is available through
local stdio.

Each upload, edit, or delete attempt writes one `slack-mcp write` JSON line
to stderr. Uploads log the file ID and byte count when available. The line
never holds tokens, cookies, file contents, or message text.
[Write Log](docs/API.md#write-log) lists the fields.

## Refresh Your Slack Session

The encrypted profile lives at `${BOKU_HOME:-~/.boku}/slack-mcp/secrets`.
It holds the `xoxc-` token and the `xoxd-` value of cookie `d` from your Slack
browser session.

Slack rotates session tokens every one to two weeks. On macOS, the server
reads fresh tokens from Chrome in three cases:

- A Slack call fails with `invalid_auth` or `token_expired`. The server
  extracts new tokens and retries the call once. Edit and delete tools skip
  this retry on purpose, so that a write never runs under a different
  session. Refresh the tokens, then call the tool again.
- A health check, which runs every 4 hours, finds credentials older than
  10 days. The server tries at most once an hour.
- You call tool `slack_refresh_tokens` or run `--refresh-tokens`.

Each case needs Chrome running with a signed-in Slack tab at `app.slack.com`.
Fresh credentials replace the encrypted profile after Slack verifies them.

Chrome auto-refresh runs only on macOS. On Linux, including WSL, refresh by
hand when a tool returns `invalid_auth` or `slack_auth_expired`:

1. Sign in to Slack at <https://app.slack.com> in a browser.
2. Run `bunx @uniquedivine/mcp-slack@latest --setup` and paste the token and
   cookie when it asks. [Manual Extraction](docs/SETUP.md#manual-extraction)
   shows where to find them.
3. Reconnect the MCP server.

## Install From Source

Requirements: Git and Bun 1.4.3 or newer. Linked executables, package scripts,
tests, and CI use Bun directly; no Node installation is needed.

```sh
git clone https://github.com/Unique-Divine/jiyuu.git
cd jiyuu
just --justfile mcp/slack/justfile install
```

Without Just, run `bun install --frozen-lockfile` inside `mcp/slack`. Command
`just link` runs `bun link`, which points command `slack-mcp` and the other
package executables at this checkout. Then configure the client:

```json
{
  "mcpServers": {
    "slack": { "command": "slack-mcp" }
  }
}
```

For a direct source launch, run `bun` with the absolute path to `src/cli.ts`.
For source changes at the same package version, restart the shared service
before reconnecting, or use `--standalone`. Check the
connected Slack identity with `slack_health_check` before you write.

## Develop

```sh
just install
just test
just check
just run
```

Run these commands from `mcp/slack`. The `bun:test` suite covers tool and
handler parity, rich message fields, edit and delete guards, the write log,
and authentication errors without sending Slack messages. Recipe `check`
builds the entrypoints to an ignored cache to catch import and syntax errors.

HTTP and web modes run through `bun src/cli.ts http` and
`bun src/cli.ts web`. [docs/WEB-API.md](docs/WEB-API.md) covers the web mode.
The Dockerfile uses Bun. Build it from this directory with `docker build .`.

Report issues in [Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu/issues)
with `mcp/slack` in the title.

## License

MIT. See [LICENSE](LICENSE).
