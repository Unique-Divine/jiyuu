# Slack MCP

Read Slack channels, DMs, threads, and search results through your own
browser session, and send, edit, or delete your messages when you ask. The
server needs no Slack app and no admin approval.

Maintained by [Unique Divine](https://uniquedivine.com) in the [Unique-Divine/jiyuu repo](https://github.com/Unique-Divine/jiyuu).

## Install

Requirements: [Bun](https://bun.sh) 1.4.3 or newer and a Slack account
signed in through a browser. The published package installs the matching
[`encrypt-secrets`](../../encrypt-secrets) executable for macOS or Linux.
If the npm helper is missing, Slack checks PATH and then downloads and verifies the pinned Jiyuu binary.
Store credentials once on each machine, then launch the server:

```sh
bunx @uniquedivine/mcp-slack@latest --setup
bunx @uniquedivine/mcp-slack@latest
```

Setup stores credentials in the encrypted Slack MCP profile. CI in
[Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu) builds and
publishes `@uniquedivine/mcp-slack` to npm from this directory when its version
changes on `main`. With tag `@latest`, command `bunx` checks npm at each
launch and runs the newest release.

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

Restart the MCP server in the client, or restart the client. In Claude Code,
run `/mcp` and reconnect the server. Because the configuration names
`@latest`, command `bunx` downloads any newer release on that launch, so the
configuration needs no edit.

A configuration copied from an older version of this README names an exact
version, such as `@uniquedivine/mcp-slack@4.5.3`, and keeps running that
version. Replace the version with `@latest` once, then restart. In Claude Code,
run `claude mcp remove slack`, then rerun the `claude mcp add` command above.

When moving from the plaintext token file, run setup once on each machine.
When the encrypted profile is missing, Slack MCP checks the launch environment
and `~/.slack-mcp-tokens.json`. It verifies the login with Slack before writing
the encrypted profile. An unchanged standalone legacy token file is removed
after encrypted readback. Use `--doctor` to see which sources are present and
`--migrate --from file` or `--migrate --from environment` if they disagree.
On macOS, `--migrate --from keychain` reads the previous Slack MCP Keychain
items on request. Remove credentials from your client launcher after migration.

Later updates reuse the encrypted profile. Tool `mcp_info` reports the
running version and whether that profile is available.

## Tools

The server has 27 Slack tools. The stdio server also lists tool `mcp_info`.
[docs/API.md](docs/API.md) documents parameters, results, and errors.

| Group | Tools |
|-------|-------|
| Session | `slack_health_check`, `slack_token_status`, `slack_refresh_tokens` |
| Read | `slack_list_conversations`, `slack_conversations_history`, `slack_get_full_conversation`, `slack_get_thread`, `slack_search_messages`, `slack_conversations_unreads`, `slack_users_info`, `slack_list_users`, `slack_users_search` |
| Write | `slack_send_message`, `slack_update_message`, `slack_update_message_unsafe`, `slack_delete_message`, `slack_delete_message_unsafe`, `slack_add_reaction`, `slack_remove_reaction`, `slack_conversations_mark` |
| Activity inbox | `slack_activity_feed`, `slack_activity_action` |
| Workflow profiles | `slack_workflow_save`, `slack_workflows` |
| Hosted only | `slack_smart_search`, `slack_catch_me_up`, `slack_triage` |

The three hosted-only tools call nothing locally and return error
`tool_requires_hosted`.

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
(`bun src/cli.js http`) hides them unless environment variable
`SLACK_MCP_ENABLE_UNSAFE_TOOLS` is `true`, because HTTP clients may not prompt
before a call.

The local stdio server includes tool `slack_admin_delete_message` for workspace
admins. It previews one top-level message identified by workspace, channel, timestamp,
and expected author. Review the text, blocks, attachments, and files in
the preview. Pass its SHA-256 fingerprint as `expected_sha256` with
`apply: true`. The tool checks workspace admin authority and the target
again before deleting, and reads back the result. It refuses threads with
replies. HTTP does not expose this tool.

Each edit or delete attempt writes one `slack-mcp write` JSON line to stderr
with the tool, channel, timestamp, status, error code, and message age. The
line never holds tokens, cookies, or message text.
[Write Log](docs/API.md#write-log) lists the fields.

## Authenticate

The server uses your browser session tokens: an `xoxc-` token and the `xoxd-`
value of cookie `d`. Run the setup helper, which stores them outside the
source tree:

```sh
bunx @uniquedivine/mcp-slack@latest --setup
```

The encrypted profile lives at
`${BOKU_HOME:-~/.boku}/slack-mcp/secrets`. After setup and a successful Slack
read, remove the legacy `~/.slack-mcp-tokens.json` if present.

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

Chrome auto-refresh runs only on macOS. On Linux, Windows, and WSL, refresh by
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

For a direct source launch, run `bun` with the absolute path to `src/cli.js`.
Restart the MCP connection after you relink or change code. Check the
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

HTTP and web modes run through `bun src/cli.js http` and
`bun src/cli.js web`. [docs/WEB-API.md](docs/WEB-API.md) covers the web mode.
The Dockerfile targets a Node image and is not a supported install path.

Report issues in [Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu/issues)
with `mcp/slack` in the title.

## License

MIT. See [LICENSE](LICENSE).
