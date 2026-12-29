# Sai MCP Server

The agent client launches `sai mcp serve` as a stdio process for Sai reads,
trade previews, live trading, and paper trading.

## Register the Server

Install the [native Sai CLI](SKILL.md#install) and make it available on `PATH`.
Register the server for your client.

```bash
sai mcp install codex --dry-run  # preview registration
sai mcp install claude          # or codex, cursor, or several at once
sai mcp install --all           # every client found on this machine
sai mcp list                    # where Sai is registered
sai mcp uninstall codex
```

- `install` registers the `sai` executable on `PATH`. The managed native launcher
  keeps its path across updates. Results per client are `added`, `replaced`,
  `unchanged`, `failed`, or `planned` with `--dry-run`.
- With no client and no `--all`, `install` asks on a terminal. Without a
  terminal, as when an agent runs it, it lists detected clients and changes
  nothing. Name the client.
- For `UNSTABLE_PATH`, install a stable launcher using the
  [open-sai installation instructions](https://github.com/SaiDotFun/open-sai#install-or-update),
  then register again.
- `--scope project` writes the project's shared config (Claude Code
  `.mcp.json`, Cursor `.cursor/mcp.json`) instead of the user's. Codex is
  user only.
- When doctor or an update reports a stale launcher, use its repair guidance.
  For example, `sai mcp install --client
  claude --scope user --repair-existing sai` edits the existing user entry
  in place. Keep the name and scope from the report.
- Doctor can warn that Sai uses a pinned launcher from a different install
  when the client starts Sai through a wrapper script. Before changing the
  registration, restart the client and call `mcp_info`. If `version` matches
  `installedVersion` and `provenance.path` is the expected install, leave the
  registration alone.
- To register a checkout build, give its absolute binary path and server
  command after `--`.
  `sai mcp install claude -- /path/to/open-sai/target/debug/sai mcp serve`
- The client must restart or reconnect to load a change. Cursor may also ask
  the person to enable `sai` in its MCP settings.
- In `mcp list`, `current` is true when the entry runs the command `install`
  would register.

The server resolves each endpoint at startup. Flags after `mcp serve` take
precedence over root flags before `mcp`. For example, `sai --endpoint ROOT_URL
mcp serve --endpoint SERVE_URL` uses `SERVE_URL`. Next come `SAI_ENDPOINT`,
`SAI_WS_ENDPOINT`, and `SAI_LCD_ENDPOINT`, then the profile config file
`$SAI_HOME/config.toml`, which defaults to `~/.sai/config.toml`. The HTTP and
LCD defaults are mainnet. Sai derives the WebSocket endpoint from the
resolved HTTP endpoint when no WebSocket override applies.
To switch networks, [set both Keeper and LCD](cli.md#switch-networks) and
reconnect the client. Call `mcp_info` to check the resolved endpoint origins
by scheme, host, and port. It omits URL paths, so two network routes on
the same origin look identical. When paths distinguish the networks, ask the
person to confirm the full URLs. Don't read MCP client config files to find
them; those files can hold credentials for other servers.

## Tools

Use the connected client's tool list to see what the server advertises. To
discover tools without registering a client, start `sai mcp serve` and send
these JSON-RPC messages on stdin, one per line. Wait for the `initialize`
response before sending `notifications/initialized` and `tools/list`.
Read the tool list from stdout.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"sai-cli-discovery","version":"1.0.0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
```

Call `mcp_info` to check the running server.
The `version` field is the Sai CLI version, and `mcpVersion` is the version
of the server's MCP library. The tool also reports endpoint origins, the active
account, and its session readiness in `trading`. When
`restartNeeded` is true, restart the client to load the installed version.
Check `logs.enabled` before looking for events in `logs.dir`. If the log
queue fills, Sai can drop events. Use `sai logs tail --surface mcp` to read
the retained events. See [Logs](cli.md#logs).

The server has 16 tools. A tool with an `action` or `view` argument accepts
only the arguments for that choice, and refuses any other argument.

- `mcp_info`: Version, endpoint origins, and the active account's session
  readiness.
- `auth_list`: Every connected account, and which one is active.
- `auth_use`: Switch the active account. Also switches it for the CLI.
- `market_read`: `view=markets` (the default) or `view=prices`.
- `account_read`: `view=overview` (the default), `positions`, `balances`, or
  `history`.
- `intent_status`: `view=status` (the default) asks Keeper about one `key`, or
  lists recent intents without a key. `view=local` lists the intents this
  machine recorded. `view=log` reads one intent's local events and Keeper's
  record of it.
- `intent_wait`: Wait for an existing intent key and return its receipt.
- `preview`: What a live trade would do. Submits nothing. `action` is `open`,
  `close`, `cancel`, `tpsl`, `leverage`, or `margin`.
- `trade_open`: Submit a previewed `open`.
- `trade_close`: Submit a previewed `close`. Pass `percent` to the preview and
  the trade to close part of the position.
- `trade_cancel`: Submit a previewed `cancel` of an order that hasn't filled.
- `trade_adjust`: Submit a previewed `tpsl`, `leverage`, or `margin` change,
  with the same `action`.
- `paper_trade`, `paper_read`, `paper_run`, `paper_intent_wait`: Simulate
  trades on Keeper prices. Follow the
  [paper MCP workflow](workflows/paper-trading.md#mcp).

A call to a name from an older version runs nothing. It returns the code
`TOOL_RENAMED`, with the tool and `action` or `view` to call in `replacement`.

Clients can ask for approval before `intent_status` and `intent_wait`. They
aren't marked read-only, because checking a key updates this machine's record
of the intent and can lift the block on new trades.

Account reads take an optional `addr`. Pass a public address to read that
account without a session. With no address, the tools use the active account
and report `addrSource` as `session`.

Use `account_read` with `view=overview` for a portfolio check. Report any
failed section that matters to the user's question. Check `sourceAgeSeconds`
even when `fetchedAt` is recent.

## Sign-In

The server lists every tool whether or not anyone is signed in. Each
`trade_*` call checks the session of the account it acts as.

If `mcp_info.session.expiryWarning` is present, tell the person when the
session expires. Renew for the same account and Keeper endpoint. Pass along
`renewalCommand` and any `renewalGuidance` separately when the report includes
them.

| `mcp_info.trading.reason` | What It Means for the Active Account |
| --- | --- |
| `signed-in` | The session is valid for this Keeper endpoint. |
| `signed-out` | There is no active account, or Sai could not load its session. |
| `expired` | The session ran out. |
| `other-endpoint` | The session belongs to another Keeper endpoint. |

Use the requested trade's `code` to diagnose its session. It can return
`SIGNED_OUT`, `SESSION_EXPIRED`, or `SESSION_UNAVAILABLE` even when
`mcp_info` reports `signed-in` for a different account.

A refused call submits nothing. Ask the person to run the account-bound
import command or `sai auth login NAME` in their own terminal, then retry.
See [Connect an Account](cli.md#connect-an-account) for the import command.

## Live Trades

Use the [live trade workflow](trading-safety.md#preview-confirm-and-follow-a-live-trade)
for account selection, confirmation, and recovery. It includes a
[worked MCP example](trading-safety.md#mcp-example) and explains
[what the digest binds](trading-safety.md#what-the-preview-digest-binds).

Trade tools use snake_case for inputs and camelCase for outputs. Pass the
preview's `previewDigest` as `preview_digest`. For market opens, also pass
`referencePrice` as `reference_price`. The `market_id` argument accepts a
numeric ID from `market_read` or an unambiguous symbol such as `"BTC"`.
Pass money, prices, leverage, and slippage as decimal strings, such as
`"100"`. Live tools refuse a JSON number for them. Paper tools accept either.

Use tool `intent_wait` with the intent's `key` and the same `addr`. Its
`timeout` argument defaults to 10 seconds and caps at 55 seconds.

## Paper Trading

Follow the [paper MCP workflow](workflows/paper-trading.md#mcp) to check the
resolved paper context, start a run, and follow a simulated order. The
`paper_intent_wait` tool takes `key`, defaults to 10 seconds, and caps at
55 seconds. The tools share the CLI journal when the server uses the same
Sai profile.
