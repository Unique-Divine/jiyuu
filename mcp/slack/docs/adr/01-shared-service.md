# One Shared Slack MCP Service per Machine

## Status

Implemented

## Context

### One Server per Chat

Codex, Claude Code, and Cursor start MCP servers as stdio child processes.
Each chat launches its own copy of whatever command the client config
names. For this package, that command is
`bunx @uniquedivine/mcp-slack@latest`. Through release 5.0, that command
was the whole Slack server: it loaded the encrypted credentials, checked
the token against Slack, built every tool, and kept a rate limiter and
caches of users and channels. The server lived as long as its chat.

On userbox on 2026-12-12, 46 of those servers were running at once. With
the `bunx` launcher and wrapper processes around each one, that came to
138 processes and 2454 MB of resident memory (RSS). They were not orphans
or leaks. Their parents were 45 live Codex chats, 1 Claude Code session,
and 2 Bun launchers. The count grew with every chat left open, and an
agent-heavy workday leaves dozens open.

Slack itself didn't force the design. Many processes can share one `xoxc`
token and `d` cookie, so per-chat servers worked. They just cost too much,
and their duplication caused real problems:

- **Memory.** Every chat paid for a full server, about 50 MB RSS each,
  whether or not it ever called a Slack tool.
- **Versions drift.** `bunx …@latest` resolves when a chat starts. A chat
  opened before a release keeps the old build for its whole life, so two
  chats on the same machine could see different tool sets.
- **Duplicated state.** Each server ran its own token health timer, rate
  limiter, write log, and lookup caches. Rate limits from Slack apply to
  the account, not the process, so 46 limiters didn't know about each
  other.
- **Slow and flaky first connect.** Claude Code often failed to connect to
  Slack at startup, more than to other MCP servers. The stdio server
  awaited the startup credential migration and a network token check
  before it answered `initialize`. With a slow network or a cold `bunx`
  cache, that exceeded the client's startup window.

### Constraints

- **Client configs stay the same.** Every machine's Codex, Claude, and
  Cursor config already says `bunx @uniquedivine/mcp-slack@latest`, and
  the dotfiles sync keeps it that way. A design that needs every config
  rewritten is a rollout across three machines and four clients.
- **Clients only speak stdio to a child.** None of the clients can be told
  to connect to a Unix socket. Each chat needs some process on its stdio.
- **No TCP port.** A localhost port is reachable by every program on the
  machine and needs its own authentication. The service listens only on a
  socket that only the user can open. Hosted mode, `slack-mcp http` in file
  `src/server-http.ts`, keeps serving remote clients over TCP with a bearer
  token, and is not part of this design.
- **Full tool set.** Local chats use the `_unsafe` tools and file uploads.
  Hosted mode hides those from remote clients, and the shared service must
  not.
- **No surprise setup.** Someone who installs the package and opens a chat
  must get a working Slack MCP without running an install command first.

## Decision

Each machine runs one long-lived Slack MCP service, `slack-mcp serve`, on
the private Unix socket `${BOKU_HOME:-~/.boku}/slack-mcp/run/mcp.sock`.
Plain `slack-mcp`, the command every chat already launches, becomes a thin
stdio relay to that socket. If no service answers, the relay starts one
itself and then connects. The service holds the credentials, token checks,
rate limiting, caches, and every tool. Each relay only copies MCP messages
between its chat and the service.

![Each chat's relay forwards to one slack-mcp serve over mcp.sock](01-shared-service.png)

```text
chat (Codex, Claude, Cursor)
  -> slack-mcp                     stdio relay, one per chat
       -> POST http://localhost/mcp over unix:mcp.sock
            -> slack-mcp serve     one per machine
                 -> one MCP Server + transport per chat session
                 -> shared credentials, token timer, rate limiter,
                    write log, user and channel caches
                 -> Slack Web API
```

### Commands

- `slack-mcp`: the relay. This is what client configs run.
- `slack-mcp serve`: the service. Normally started by the relay or by
  systemd, not by hand.
- `slack-mcp service install`: writes and enables the systemd user unit
  `slack-mcp.service`. Optional.
- `slack-mcp --standalone`: the per-chat server from before, for debugging
  or for a machine without Unix sockets (Windows).
- `slack-mcp http` and `slack-mcp web`: unchanged.

### Starting the Service

```text
relay starts
  -> connect to mcp.sock
       answers, same or newer version -> relay
       answers, older version         -> ask it to drain, then start a new one
       no answer                      -> take run/start.lock, check again
                                         -> systemctl --user start slack-mcp
                                            if the unit is installed
                                         -> else spawn detached `slack-mcp serve`,
                                            logging to run/service.log
                                         -> wait for the socket (45 s bound)
                                         -> relay, or exit naming the step
                                            that failed and the log path
```

The startup lock means two chats opening at once start one service, not
two. The service also takes `run/serve.lock` for its whole life, so a
second `serve` exits at once. Without the systemd unit, the service runs
as a detached process that outlives the chat that started it. With the
unit, systemd owns it, restarts it after a crash (`Restart=on-failure`),
and starts it at login (`WantedBy=default.target`).

The unit's `ExecStart` runs a small shell guard. It starts the installed
entry `run/systemd-entry.ts` when that file exists. Otherwise it runs
`bun x --bun @uniquedivine/mcp-slack@latest serve`. The entry is a symlink
into the `bunx` cache, which lives under `/tmp` and is cleared at reboot.
On userbox's first reboot the service came up through that fallback.

### Socket Safety

These checks follow the Telegram MCP service on the same machines.

- The run directory is mode 0700 and its parents must not be writable by
  others. The socket is mode 0600.
- Before connecting, the relay checks that the socket is a socket, owned
  by the user, with mode 0600.
- The service replaces a stale socket only when it is a socket owned by
  the user and nothing answers on it.
- The unit sets `UMask=0077` and holds no secrets. Credentials stay in the
  encrypted store under `$BOKU_HOME/slack-mcp/secrets`.

Anyone who can open the socket can already read the user's encrypted
store, so the socket needs no further authentication.

### Reconnecting Without the Chat Noticing

The relay keeps the chat's `initialize` request and `initialized`
notification. When the service restarts, after a crash or an upgrade, the
relay reconnects, replays both, discards the duplicate `initialize`
response, and continues relaying. If the new service reports a different
version, the relay sends `notifications/tools/list_changed`, so the chat
reloads the tool list. Without the replay, every open chat would lose Slack
whenever the service restarted.

### One Version per Machine

Every request carries the relay's package version in header
`x-slack-mcp-client-version`. A relay newer than the service asks it to
drain with `POST /drain`. A draining service returns 503 to new work and
exits once its calls in flight finish. The relay that asked then starts the
new version, and every other chat reconnects to it through the replay. If
calls are still running after 30 seconds, the old service stops draining
and keeps serving, because exiting would interrupt a write. The upgrade
waits for a later relay. The service records the newest version it has seen in
`run/newest-version`, so an older relay never downgrades a newer service.

### Per-Chat State

Each MCP session in the service gets its own server and transport. State
that belongs to one chat lives on its session:

- The edit-guard session pin.
- The age limit for edits and deletes. Each relay sends its configured
  limit, 168 hours by default. The service applies the stricter of the
  relay's and its own.
- The update-check and upsell preferences.
- Cancellation. A `notifications/cancelled` aborts that call's
  `AbortSignal`, even while its request body is still arriving. Closing
  the session or dropping the HTTP connection aborts that session's calls.

State that belongs to the Slack account is shared: credentials, the token
health timer, the write log, and the user and channel caches. A session
idle for 30 minutes is closed. A relay that exits deletes its sessions
within 600 ms.

Guarded writes, such as editing a message only if it still matches what
the caller read, run within 300 ms of their verification read. That keeps
another chat's write from landing in between.

### Faster First Connect

The service does the startup credential migration and the token health
check once, when it starts. The relay answers nothing itself and has no
network work before connecting, so `initialize` returns as fast as the
socket round trip. A relay migrates credentials only when it finds a
legacy source (a `~/.slack-mcp-tokens.json` file or `SLACK_TOKEN` and
`SLACK_COOKIE` in its environment), so the service can start with them in
the encrypted store.

## Considered Options

### Keep One Server per Chat

No new code. It keeps every problem in the context above. Rejected.

### Point Clients at Hosted HTTP Mode

Clients can connect to a Streamable HTTP MCP server by URL, which would
remove the per-chat process entirely. They connect only over TCP, though,
so this needs a localhost port with token authentication and a rewrite of
every client config. It also loses auto-start: if the service isn't
running, the chat has no Slack. Hosted mode also hides the `_unsafe` tools.
Rejected in favor of the socket.

### A Native Relay Binary

The relay's job is small, so a compiled relay in Rust or Go would take
about 1–2 MB per chat, against about 26 MB for the Bun relay plus about
7.5 MB for its `bunx` launcher. The configs would have to point at the
installed binary rather than `bunx …@latest`, which breaks the convention
that every client config follows the latest release. Bun's cost is memory
held while a chat is open, not CPU, so the Bun relay stays. Deferred.

### A Raw Socket and `socat`

The service could accept newline-delimited JSON-RPC on a second socket, and
the relay could be a stock tool such as `socat`. That loses auto-start,
initialize replay, version drain, and the per-session headers, which are
the stability half of this decision. Rejected.

### A Cross-Session Rate-Limit Cooldown

When Slack returned 429 to one chat, the service briefly made every chat
wait out the cooldown. Review found that waiting between a guarded read and
its write let other chats' writes land in between, and that canceled sends
could still go out. The shared cooldown was removed. Each call backs off on
its own 429, as standalone servers did. Deferred for a redesign.

## Consequences

### Measured on userbox

| | Chats | Slack processes | Memory (RSS) | Per chat |
| --- | --- | --- | --- | --- |
| Per-chat servers, before | 46 | 138 | 2454 MB | about 53 MB |
| Shared service, after a reboot | 19 | 41 | 719 MB | about 34 MB |

In the second row, the service is 67 MB plus a 7 MB `bun x` wrapper. Each
chat adds a relay of about 26 MB and a `bunx` launcher of about 7.5 MB.

RSS counts pages shared between processes once in each process, so both
rows overstate real use. Proportional set size (PSS) splits shared pages
between the processes that map them. In a controlled run, five chats plus
the service used 56–62 MiB PSS, against 121–124 MiB for five standalone
servers, which is about half.

`initialize` through the relay took 801 ms when the relay had to start the
service first, and 113–144 ms once the service was running. Before, the
stdio server answered `initialize` only after a network token check.

### What Changes for Users

- Nothing in client configs. The same `bunx …@latest` command now starts a
  relay.
- A new release reaches every open chat once any chat starts with it: that
  relay drains the old service, and the others reconnect to the new one.
- `mcp_info` reports the mode (`service` or `standalone`), the socket, the
  service PID and version, and the relay version.
- Restarting a chat is no longer needed to recover from a service crash.

### Costs and Limits

- Each open chat still holds about 34 MB RSS for its relay and launcher,
  mostly the Bun runtime. The service removes the duplicated server, not
  the per-chat process.
- One process failing affects every chat. systemd's `Restart=on-failure`
  and the relay's reconnect cover a crash. A hang would need a health
  check, which the service doesn't have.
- Without the systemd unit, a detached service survives until it is
  killed or the machine reboots, and nothing restarts it after a crash
  until the next relay starts.
- Unix sockets only. Windows uses `--standalone`.
- The systemd entry links into the `bunx` cache under `/tmp`. After a
  reboot the unit uses its `bun x …@latest` fallback, which resolves the
  package again before the service starts.
- Open follow-ups from review: a redesigned shared 429 backoff, retrying a
  request whose body was lost in a reconnect, downgrade handling after a
  crash, the drain version claim, faster restarts than systemd's default,
  and a race in the detached fallback.
