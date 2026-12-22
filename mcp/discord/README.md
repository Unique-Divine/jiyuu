# Discord MCP

Read and manage Discord servers through a bot account over MCP. The server
covers messages, channels, forums, reactions, webhooks, roles and members, with
stdio and streamable HTTP transports. It is maintained as part of Jiyuu.

Imported from [barryyip0625/mcp-discord](https://github.com/barryyip0625/mcp-discord)
at v1.4.0 and run from TypeScript source with Bun. Original source and license:
[IMPORT.json](IMPORT.json), [NOTICE](NOTICE) and [LICENSE](LICENSE).

## Install

Requirements: [Bun](https://bun.sh) 1.4.3 or newer and a Discord bot token.
[Discord Bot Setup](#discord-bot-setup) explains how to get the token. Run the
latest published package:

```sh
bunx @uniquedivine/mcp-discord@latest --setup
bunx @uniquedivine/mcp-discord@latest
```

CI in [Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu) builds and
publishes `@uniquedivine/mcp-discord` to npm from this directory when its
version changes on `main`. With tag `@latest`, command `bunx` checks npm at
each launch and runs the newest release.

### Claude Code

```sh
claude mcp add discord -- bunx @uniquedivine/mcp-discord@latest
```

### Codex

Add this entry to file `~/.codex/config.toml`:

```toml
[mcp_servers.discord]
command = "bunx"
args = ["@uniquedivine/mcp-discord@latest"]
```

### Cursor

Add this entry to file `~/.cursor/mcp.json`, or to file `.cursor/mcp.json` in
a project:

```json
{
  "mcpServers": {
    "discord": {
      "command": "bunx",
      "args": ["@uniquedivine/mcp-discord@latest"]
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
version, such as `@uniquedivine/mcp-discord@1.3.9`, and keeps running that
version. Replace the version with `@latest` once, then restart. In Claude Code,
run `claude mcp remove discord`, then rerun the `claude mcp add` command above.

## Install From Source

Requirements: Git and Bun 1.4.3 or newer. No Node installation or build step
is needed; Bun runs the TypeScript entrypoints directly.

```sh
git clone https://github.com/Unique-Divine/jiyuu.git
cd jiyuu
just --justfile mcp/discord/justfile install
```

Without Just, run `bun install --frozen-lockfile` inside `mcp/discord`. To make
the `mcp-discord` command available, run `just link` in that directory. This
uses `bun link` and points the command at this source checkout.

## Discord Bot Setup

- A Discord bot with appropriate permissions
  - Bot token (obtainable from the [Discord Developer Portal](https://discord.com/developers/applications))
  - Message Content Intent enabled
  - Server Members Intent enabled
  - Presence Intent enabled
- Permissions required in your Discord server:

  #### Easiest Setup
  - Administrator (Recommended for quick setup and full functionality)

  #### Or, select only the required permissions:
  - Send Messages
  - Create Public Threads
  - Send Messages in Threads
  - Manage Messages
  - Manage Threads
  - Manage Channels
  - Manage Webhooks
  - Manage Roles
  - Add Reactions
  - View Channel

- Add your Discord bot to your server
  - To add your Discord bot to your server, use one of the following invite links (replace `INSERT_CLIENT_ID_HERE` with your bot's client ID):
    - **Administrator (full access):**
        https://discord.com/oauth2/authorize?client_id=INSERT_CLIENT_ID_HERE&scope=bot&permissions=8
    - **Custom permissions (minimum required):**
        https://discord.com/oauth2/authorize?client_id=INSERT_CLIENT_ID_HERE&scope=bot&permissions=52076489808

> **Note:**  
> According to Discord's security model, a bot can only access information from servers it has been explicitly added to.  
> If you want to use this MCP server to access a specific Discord server, you must add the bot to that server first.  
> Use the invite link below to add the bot to your target server.

## Configure

When the encrypted profile is missing, Discord MCP can import a bot token
from the launch environment or the old stdio `--config` argument. It verifies
the bot with Discord before creating the encrypted profile. Run `--doctor`
to check the profile, then remove the old token from your client configuration.

Run `--setup` in a private terminal and enter the bot token at the hidden
prompt. If the npm helper is missing, Discord checks PATH and then downloads and verifies the pinned Jiyuu binary. Discord uses the npm [`encrypt-secrets`](../../encrypt-secrets) helper to load
the token from the encrypted profile. The `discord_login` tool is available in standalone mode.

### Shared Stdio Transport

The plain command `bunx @uniquedivine/mcp-discord@latest` starts a lightweight
stdio relay. The relay starts or attaches to one daemon per encrypted profile
through `${BOKU_HOME:-$HOME/.boku}/discord-mcp/run/mcp.sock`. The daemon owns
the Discord gateway connection. Multiple relay processes in a process monitor
are expected. They share the daemon's client and credentials.

The command `--transport stdio` uses the same relay. Run `--standalone` to
restore the previous per-chat behavior, including runtime login. Run
`--doctor` to inspect the profile and service. Starting `serve` directly runs
the private daemon; ordinary clients do not need this command.

Restart chats running older standalone releases once after upgrading.
A newer relay replaces an older detached daemon after active calls finish.
If the drain takes too long, the upgrade is deferred. A lost tool response
may have executed, so check Discord before retrying a write.

See [shared service ADR](../../docs/02-discord-shared-service.md) for lifecycle details.

### Stdio Configuration

`src/index.ts` is the stdio entrypoint for command-based MCP clients. From a
source checkout:

```json
{
  "mcpServers": {
    "discord": {
      "command": "bun",
      "args": ["/path/to/jiyuu/mcp/discord/src/index.ts"]
    }
  }
}
```

After `just link`, `"command": "mcp-discord"` with no arguments also works.
`just run` starts the same entrypoint from this directory. Dotfiles sync
uses the published package by default.

### Streamable HTTP Transport

Set up the encrypted bot profile before starting a shared process:

```sh
bun --no-env-file x @uniquedivine/mcp-discord@latest --transport http --shared --host 127.0.0.1 --port 8123
```

Point clients at `http://127.0.0.1:8123/mcp`. All HTTP sessions share one
Discord client and bot identity. The same process also accepts private Unix socket relays. The shared process loads the encrypted
profile and omits `discord_login`. `GET /healthz` returns 200 when
the Discord client is ready and 503 while it is connecting or disconnected.
When systemd supplies a valid `INVOCATION_ID`, readiness responses include
`X-Discord-MCP-Invocation-ID` so the service manager can identify the instance.
An initial login failure exits with an error so a service manager can retry.

For a legacy systemd HTTP-only deployment, upgrade the service package and restart
the unit before connecting the relay. The package respects an enabled
`mcp-discord.service` for the default profile.

Shared HTTP only binds to loopback and trusts local processes. Anyone who
can reach the port can call tools with the bot's permissions, including
sends and deletes. Use it on a workstation where you trust local users.

Both `src/index.ts` and `src/app.ts` accept `--transport http` from a source
checkout. Without `--shared`, HTTP retains runtime login, defaults to port
8080, and permits an explicit non-loopback `--host` or `HTTP_HOST` with a
warning. Both entrypoints serve the same tools. The `src/app.ts` entrypoint
retains its original gateway intents without Server Members.

HTTP clients must send the `Mcp-Session-Id` header returned by `initialize`
on subsequent requests. The server expires sessions after 30 minutes of
inactivity. Clients receiving HTTP 404 for a stale session should initialize
again without a session ID, including after a service restart.

Both entrypoints reject requests whose `Host` header is not
`127.0.0.1`, `localhost` or `[::1]` on the bound port, or the explicit
`--host`, with HTTP 403. A browser `Origin`, when sent, must match one of those
too. This blocks DNS rebinding, where a web page points its own hostname at
127.0.0.1. Requests without `Origin`, as MCP clients send them, are allowed.
`HTTP_ALLOWED_HOSTS` (comma-separated `host[:port]`) adds names, which a
wildcard bind such as `0.0.0.0` needs for remote clients.

## Tools Documentation

### Basic Functions

- `discord_login`: Login to Discord from stdio or unshared HTTP
- `discord_list_servers`: List all Discord servers the bot is a member of
- `discord_send`: Send a message to a specified channel
- `discord_get_server_info`: Get Discord server information

### Channel Management

- `discord_create_text_channel`: Create a text channel
- `discord_create_forum_channel`: Create a forum channel
- `discord_create_voice_channel`: Create a voice channel
- `discord_edit_channel`: Edit a channel name, topic, parent category, or position
- `discord_delete_channel`: Delete a channel
- `discord_create_category`: Create a channel category
- `discord_edit_category`: Edit a channel category
- `discord_delete_category`: Delete a channel category
- `discord_set_channel_permissions`: Set permission overrides for a role or user on a channel/category
- `discord_remove_channel_permissions`: Remove permission overrides from a channel/category

### Forum Functions

- `discord_get_forum_channels`: Get a list of forum channels
- `discord_create_forum_post`: Create a forum post
- `discord_get_forum_post`: Get a forum post
- `discord_list_forum_threads`: List active and archived threads in a forum channel
- `discord_reply_to_forum`: Reply to a forum post
- `discord_get_forum_tags`: Get all available tags for a forum channel
- `discord_set_forum_tags`: Replace the available tags for a forum channel
- `discord_update_forum_post`: Update a forum post's title, tags, archived state, or locked state
- `discord_delete_forum_post`: Delete a forum post

### Messages and Reactions

- `discord_search_messages`: Search messages in a server
- `discord_read_messages`: Read channel messages (supports `before`, `after`, `around` params — accepts snowflake IDs or ISO 8601 dates like `"2025-03-01T00:00:00Z"`)
- `discord_edit_message`: Edit a bot-authored message
- `discord_add_reaction`: Add a reaction to a message
- `discord_add_multiple_reactions`: Add multiple reactions to a message
- `discord_remove_reaction`: Remove a reaction from a message
- `discord_delete_message`: Delete a specific message from a channel

### Webhook Management

- `discord_create_webhook`: Creates a new webhook for a Discord channel
- `discord_send_webhook_message`: Sends a message to a Discord channel using a webhook
- `discord_edit_webhook`: Edits an existing webhook for a Discord channel
- `discord_delete_webhook`: Deletes an existing webhook for a Discord channel

### Role Management

- `discord_list_roles`: List all roles in a server
- `discord_create_role`: Create a role with color, hoist, mentionable, and permission options
- `discord_edit_role`: Edit an existing role
- `discord_delete_role`: Delete a role
- `discord_assign_role`: Assign a role to a member
- `discord_remove_role`: Remove a role from a member

### Member Management

- `discord_list_members`: List members in a server with roles
- `discord_get_member`: Get detailed information about a specific member

## Development

```sh
just test   # bun:test suite, each file isolated so module mocks do not leak
just check  # bun check, then a Bun build of both entrypoints
```

## License

MIT. See [LICENSE](LICENSE) for the original copyright notice and
[NOTICE](NOTICE) for provenance.
