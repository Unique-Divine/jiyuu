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
the token's age and refreshed it when needed, built every tool, and kept a
rate limiter and caches of users and channels. The server lived as long as its chat.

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
- **Duplicated state.** Each server ran its own token health timer, write
  log, and lookup caches, and checked the same credentials on its own.
- **Slow and flaky first connect.** Claude Code often failed to connect to
  Slack at startup, more than to other MCP servers. The stdio server
  awaited the startup credential migration and the token health check
  before it answered `initialize`. With fresh credentials the health check
  is local, but a legacy migration or a token refresh reaches the network.
  With a slow network or a cold `bunx` cache, startup could exceed the
  client's window.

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
  `src/server-http.ts`, keeps serving remote clients over TCP. It requires
  a bearer token unless an operator sets its explicit local-testing bypass,
  and it is not part of this design.
- **Full tool set.** Local chats use the `_unsafe` tools and file uploads.
  Hosted mode hides the `_unsafe` tools unless an operator sets
  `SLACK_MCP_ENABLE_UNSAFE_TOOLS=true`. The shared service always serves
  them.
- **No surprise setup.** Opening a chat must start whatever server the
  chat needs, with no install command first. Slack credentials still come
  from `--setup` or a migration: without them the server starts and lists
  its tools, and authenticated calls fail until a profile exists.

## Decision

Each machine runs one long-lived Slack MCP service, `slack-mcp serve`, on
the private Unix socket `${BOKU_HOME:-~/.boku}/slack-mcp/run/mcp.sock`.
Plain `slack-mcp`, the command every chat already launches, becomes a thin
stdio relay to that socket. If no service answers, the relay starts one
itself and then connects. The service holds the credentials, token checks,
caches, write log, and every tool. Each relay only copies MCP messages
between its chat and the service.

Strictly, there is one service per `BOKU_HOME`: the socket, locks, and
checks all live in its run directory, so two `BOKU_HOME` directories on one
machine run two services. Every machine here uses one.

![Each chat's relay forwards to one slack-mcp serve over mcp.sock](images/01-slack-shared-service.png)

```text
chat (Codex, Claude, Cursor)
  -> slack-mcp                     stdio relay, one per chat
       -> POST http://localhost/mcp over unix:mcp.sock
            -> slack-mcp serve     one per machine
                 -> one MCP Server + transport per chat session
                 -> shared credentials, token timer, write log,
                    user and channel caches
                 -> Slack Web API
```

### Commands

- `slack-mcp`: the relay. This is what client configs run.
- `slack-mcp serve`: the service. Normally started by the relay or by
  systemd, not by hand.
- `slack-mcp service install`: writes and enables the systemd user unit
  `slack-mcp.service`. Optional.
- `slack-mcp --standalone`: the per-chat server from before, for debugging
  or for a machine without Unix sockets. Native Windows still lacks a
  packaged credential helper, so the compatibility guide sends Windows
  users to WSL, where the shared service works.
- `slack-mcp http` and `slack-mcp web`: unchanged.

### Starting the Service

```text
relay starts
  -> connect to mcp.sock
       answers, same or newer version -> relay
       answers, older version         -> ask it to drain, then start a new one
       no answer                      -> take run/start.lock, check again
                                         -> systemctl --user start slack-mcp
                                            if the unit is installed, enabled,
                                            and set to this BOKU_HOME
                                         -> spawn detached `slack-mcp serve`,
                                            logging to run/service.log, when
                                            there is no such unit, when
                                            `systemctl start` fails, or when
                                            the unit started but its socket
                                            didn't appear within 2 s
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

Because the relay falls back to a detached service whenever the unit is
disabled, points at another `BOKU_HOME`, or doesn't bring its socket up,
a service can be running outside systemd even on a machine with the unit
installed. Its log is then `run/service.log`, not the systemd journal.
`mcp_info` reports mode `service` either way, so check
`systemctl --user status slack-mcp` for the PID it shows, or read both
logs.

The unit's `ExecStart` runs a small shell guard. It starts the installed
entry `run/systemd-entry.ts` when that path resolves to a regular file.
Otherwise it runs `bun x --bun @uniquedivine/mcp-slack@latest serve`. The
entry is a symlink to a package's CLI. `service install` creates it, and
a newer relay starting the unit points it at its own build, so after a
reboot the unit can run a different build from the one that installed it.
While the symlink's target survives, the unit keeps using it. When the
target was in the `bunx` cache under `/tmp` and a reboot cleared it, the
guard falls back. On userbox's first reboot the service came up through
that fallback.

### Socket Safety

These checks follow the Telegram MCP service on the same machines.

- The run directory is mode 0700. It, `slack-mcp`, and `BOKU_HOME` must
  be owned by the user and not writable by others. Directories above
  `BOKU_HOME` aren't checked. The socket is mode 0600.
- Before connecting, the relay checks that the socket is a socket, owned
  by the user, with mode 0600.
- The service replaces a stale socket only when it is a socket owned by
  the user and nothing answers on it.
- The service answers only requests with `Host: localhost` and no
  `Origin` header. A hand-made probe that sends another `Host` or any
  `Origin` gets 403.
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

Every MCP request and drain request carries the relay's package version
in header `x-slack-mcp-client-version`. The relay's `GET /health` probe,
which reads the service's version, doesn't need it. A relay newer than the service asks it to
drain with `POST /drain`. A draining service returns 503 to new work and
exits once its calls in flight finish. The relay that asked then starts the
new version, and every other chat reconnects to it through the replay. If
calls are still running after 30 seconds, the old service stops draining
and keeps serving, because exiting would interrupt a write. The relay that
asked then fails to start, with an error naming the log, and its chat has
no Slack until it retries. The upgrade waits for a later relay.

A running service never drains for an older relay. Nothing stops an older
relay from starting its own build when no service is running, though. If
a newer detached service crashes, the next relay to notice may be an old
one, and it starts the old build. The service records the newest version
it has seen in `run/newest-version`. An older build started after a newer
one still serves, without the newer tools, until a newer relay drains it.
The signs are a warning on the relay's stderr and the `newerServiceVersion`
field in `mcp_info`.

### Per-Chat State

Each MCP session in the service gets its own server and transport. State
that belongs to one chat lives on its session:

- The edit-guard session pin.
- The age limit for edits and deletes. Each relay sends its configured
  limit, 168 hours by default. The service applies the stricter of the
  relay's and its own.
- The update-check and upsell preferences.
- Cancellation. A `notifications/cancelled` aborts that call's
  `AbortSignal`. If it arrives while the call's request body is still
  uploading, before the call has a signal, the service records the
  request ID and never dispatches the call. A dropped HTTP connection
  aborts the call that was using it. Closing the session aborts all of its
  calls.

State that belongs to the Slack account is shared: credentials, the token
health timer, the write log, and the user and channel caches.

A relay that exits normally sends `DELETE` for each of its sessions and
gives up after 600 ms. A relay killed with `SIGKILL` sends nothing. A
session it didn't reach, or one with calls still running, stays open. The service sweeps sessions every 30 minutes and closes those
idle for 30 minutes, so a leftover session can stay open for nearly an
hour.

Guarded writes, such as editing a message only if it still matches what
the caller read, are sent only while their verification read is at most
300 ms old. That narrows the window for another write to land in between,
but doesn't close it. Two chats can verify the same message within 300 ms
and both send edits, and the second edit overwrites the first.

### Faster First Connect

Once the service is running, the relay has no network work before
connecting. `initialize` costs the relay's startup, a `GET /health` probe
of the service, and the forwarded request, all over the socket. The service runs the startup credential migration and the token
health check once, when it starts, instead of once per chat.

Two cases still wait on that work:
- **A cold service.** The service finishes its credential startup,
  including the token health check, before it binds the socket. The first
  chat after a boot waits for it: 801 ms on userbox, against 113–144 ms
  warm.
- **Legacy credentials.** A relay that finds a legacy source (a
  `~/.slack-mcp-tokens.json` file, or `SLACK_TOKEN` and `SLACK_COOKIE` in
  its environment) migrates it into the encrypted store before it
  connects. That migration verifies the credentials with Slack, and the
  45-second startup bound starts only after it. Once the encrypted
  profile exists, later relays skip the import. The import deletes a
  legacy JSON file that holds only Slack credentials. Credentials in a
  launcher's environment configuration stay there, and a JSON file that
  holds other settings is kept. Remove those by hand. If Slack rejects the credentials, no profile is
  written, and every later relay tries again.

## Considered Options

### Keep One Server per Chat

No new code. It keeps every problem in the context above. Rejected.

### Point Clients at Hosted HTTP Mode

Clients can connect to a Streamable HTTP MCP server by URL, which would
remove the per-chat process entirely. They connect only over TCP, though,
so this needs a localhost port with token authentication and a rewrite of
every client config. It also loses auto-start: if the service isn't
running, the chat has no Slack. Hosted mode also hides the `_unsafe` tools
unless an operator enables them, and it filters out the upload tool even
then. Rejected in favor of the socket.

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
could still go out. The shared cooldown was removed, so 429 handling is the
same as in a standalone server. A request that can safely be retried backs
off and retries on its own. A guarded write fails at once on 429 rather
than retrying after its verification read goes stale. Slack applies rate
limits per app, method, and workspace, so it can throttle two chats for
the same request, and each handles its 429 alone. One chat's 429 doesn't
stop another from sending. Deferred for a redesign.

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
stdio server answered `initialize` only after its startup credential work,
which reaches the network for a legacy migration or a token refresh.

### What Changes for Users

- Nothing in client configs. The same `bunx …@latest` command now starts a
  relay.
- A new release reaches every open shared-mode chat once any chat starts
  with it: that relay drains the old service, and the other relays
  reconnect to the new one. Two exceptions: a chat still running a pre-5.2
  standalone server keeps its old build until it restarts, and a drain
  that times out leaves the old service serving while the upgrading
  relay fails to start.
- `mcp_info` reports the mode (`service` or `standalone`), the socket, the
  service PID and version, and the relay version.
- Restarting a chat is no longer needed to recover from a service crash.
  The relay starts a new service on its next request and replays the
  handshake. A write that was in flight when the service crashed has an
  unknown outcome, and the chat sees an error for it.

### Costs and Limits

- Each open chat still holds about 34 MB RSS for its relay and launcher,
  mostly the Bun runtime. The service removes the duplicated server, not
  the per-chat process.
- One process failing affects every chat. systemd's `Restart=on-failure`
  and the relay's reconnect cover a crash. Nothing covers a hang. The
  relay's `GET /health` probe only times out, and systemd has no watchdog
  for the service, so a hung service stays up until someone kills it.
- Without the systemd unit, a detached service survives until it is
  killed or the machine reboots. After a crash, nothing restarts it until
  a relay sends its next request; any open relay does that on its own.
- Unix sockets only. Windows users run it under WSL.
- When the unit's entry points into the `bunx` cache under `/tmp` and a
  reboot clears it, the unit uses its `bun x …@latest` fallback, which
  resolves the package again before the service starts. That was the case
  on userbox.
- Open follow-ups from review:
  - A redesigned shared 429 backoff.
  - A guarded edit can land at Slack while its HTTP 200 response is lost,
    even with the relay and service still connected, so the chat sees a
    failure. The fix is to read the message back before suggesting a
    retry.
  - An old build can replace a newer service after a crash.
  - The drain request trusts the version the relay claims.
  - `systemctl restart` can interrupt an upload still running after the
    30-second drain.
  - A race in the detached fallback.
