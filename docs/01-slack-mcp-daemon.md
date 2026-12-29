# Shared Slack MCP Daemon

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

Slack lets multiple processes use the same `xoxc` token and `d` cookie.
Running a server per chat had four costs.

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
  machine and needs its own authentication. The daemon uses a private Unix
  socket accessible only to the user. Hosted mode, `slack-mcp http` in file
  `src/server-http.ts`, keeps serving remote clients over TCP. It requires
  a bearer token unless an operator sets its explicit local-testing bypass,
  and it is not part of this design.
- **Full tool set.** Local chats use the `_unsafe` tools and file uploads.
  Hosted mode hides the `_unsafe` tools unless an operator sets
  `SLACK_MCP_ENABLE_UNSAFE_TOOLS=true`. The local daemon always includes them.
- **No surprise setup.** Opening a chat must start whatever server the
  chat needs, with no install command first. Slack credentials still come
  from `--setup` or a migration: without them the server starts and lists
  its tools, and authenticated calls fail until a profile exists.

## Decision

Run one Slack MCP daemon per `BOKU_HOME`. Each chat starts `slack-mcp` as a
stdio relay. The relay connects to the daemon over the private Unix socket
`${BOKU_HOME:-~/.boku}/slack-mcp/run/mcp.sock` and starts `slack-mcp serve`
if no daemon answers.

The daemon shares credentials, token checks, caches, and the write log
across chats. Each chat keeps its own MCP session. Two `BOKU_HOME`
directories on the same machine have separate sockets and locks, so each
runs its own daemon.

![Each chat's relay forwards to one slack-mcp serve over mcp.sock](images/01-slack-mcp-daemon.png)

```text
chat (Codex, Claude, Cursor)
  -> slack-mcp                     stdio relay, one per chat
       -> POST http://localhost/mcp over unix:mcp.sock
            -> slack-mcp serve     one per BOKU_HOME
                 -> one MCP Server + transport per chat session
                 -> shared credentials, token timer, write log,
                    user and channel caches
                 -> Slack Web API
```

### Commands

- `slack-mcp`: the relay. This is what client configs run.
- `slack-mcp serve`: runs the daemon in the foreground. The relay or
  systemd normally starts it.
- `slack-mcp service install`: writes and enables the systemd user unit
  `slack-mcp.service`. Optional.
- `slack-mcp --standalone`: the per-chat server from before, for debugging
  or for a machine without Unix sockets. Native Windows still lacks a
  packaged credential helper, so the compatibility guide sends Windows
  users to WSL, where the shared daemon works.
- `slack-mcp http` and `slack-mcp web`: unchanged.

### Starting the Daemon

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

The startup lock lets only one relay start the daemon at a time. The
daemon holds `run/serve.lock` until it exits. A second `serve` exits
immediately. A detached daemon outlives the chat that started it. With the
user unit enabled, systemd starts the daemon at login
(`WantedBy=default.target`) and restarts it after a crash
(`Restart=on-failure`).

Even with the unit installed, the relay can start a detached daemon if
the unit is disabled, uses a different `BOKU_HOME`, or fails to open the
socket in time. Both modes report `service` in `mcp_info`. Compare the PID
with `systemctl --user status slack-mcp` to find the right log. A detached
daemon writes to `run/service.log`. The systemd unit uses the journal.

The unit's `ExecStart` runs a small shell guard. It starts the installed
entry `run/systemd-entry.ts` when that path resolves to a regular file.
Otherwise it runs `bun x --bun @uniquedivine/mcp-slack@latest serve`. The
entry is a symlink to a package's CLI. `service install` creates it, and
a newer relay starting the unit points it at its own build, so after a
reboot the unit can run a different build from the one that installed it.
While the symlink's target survives, the unit keeps using it. When the
target was in the `bunx` cache under `/tmp` and a reboot cleared it, the
guard falls back. On userbox's first reboot the daemon came up through
that fallback.

### Socket Safety

The daemon follows the same socket rules as Telegram MCP.

- The run directory is mode 0700. It, `slack-mcp`, and `BOKU_HOME` must
  be owned by the user and not writable by others. Directories above
  `BOKU_HOME` aren't checked. The socket is mode 0600.
- Before connecting, the relay checks that the socket is a socket, owned
  by the user, with mode 0600.
- The daemon replaces a socket only if the user owns it and nothing
  answers on it.
- The daemon accepts only requests with `Host: localhost` and no
  `Origin` header. A probe that sends another `Host` or any
  `Origin` gets 403.
- The unit sets `UMask=0077` and holds no secrets. Credentials stay in the
  encrypted store under `$BOKU_HOME/slack-mcp/secrets`.

Anyone who can open the socket can already read the user's encrypted
store, so the socket needs no further authentication.

### Reconnecting After a Restart

The relay saves the chat's `initialize` request and `initialized`
notification. When the daemon restarts, after a crash or an upgrade, the
relay reconnects, replays both, discards the duplicate `initialize`
response, and continues relaying. If the new daemon reports a different
version, the relay sends `notifications/tools/list_changed`, so the chat
reloads the tool list. Without the replay, every open chat would lose Slack
whenever the daemon restarted.

### Daemon Upgrades

The relay sends its package version in the `x-slack-mcp-client-version`
header on MCP and drain requests. It checks the daemon's version with
`GET /health`, which needs no version header.

A newer relay sends `POST /drain`. The daemon returns 503 for new work
and exits when active calls finish. The relay starts the new version,
and the other relays reconnect and replay their handshakes.

If calls are still running after 30 seconds, the daemon resumes accepting
work to avoid interrupting a write. The upgrading relay exits with an
error that names the log file. That chat must retry to connect to Slack.

A running daemon never drains for an older relay. Nothing stops an older
relay from starting its own build when no daemon is running, though. If
a newer detached daemon crashes, the next relay to notice may be an old
one, and it starts the old build. The daemon records the newest version
it has seen in `run/newest-version`. An older build started after a newer
one still serves, without the newer tools, until a newer relay drains it.
The signs are a warning on the relay's stderr and the `newerServiceVersion`
field in `mcp_info`.

### Per-Chat State

Each MCP session in the daemon gets its own server and transport. State
that belongs to one chat lives on its session:

- The edit-guard session pin.
- The age limit for edits and deletes. Each relay sends its configured
  limit, 168 hours by default. The daemon applies the stricter of the
  relay's and its own.
- The update-check and upsell preferences.
- Cancellation. A `notifications/cancelled` aborts that call's
  `AbortSignal`. If it arrives while the call's request body is still
  uploading, before the call has a signal, the daemon records the
  request ID and never dispatches the call. A dropped HTTP connection
  aborts the call that was using it. Closing the session aborts all of its
  calls.

State that belongs to the Slack account is shared: credentials, the token
health timer, the write log, and the user and channel caches.

On exit, the relay sends `DELETE` for each session and waits up to 600 ms.
A relay killed with `SIGKILL` sends nothing. Sessions with active calls or
a missing `DELETE` stay open. Every 30 minutes, the daemon closes sessions
that have been idle for at least 30 minutes. An abandoned session can
therefore stay open for nearly an hour.

Guarded writes, such as editing a message only if it still matches what
the caller read, are sent only while their verification read is at most
300 ms old. That narrows the window for another write to land in between,
but doesn't close it. Two chats can verify the same message within 300 ms
and both send edits, and the second edit overwrites the first.

### Faster First Connect

The daemon migrates credentials and checks token health once at startup.
With a warm daemon, the relay starts, probes `GET /health`, and forwards
`initialize` over the socket. Two cases can delay the first connection.

- **Cold start.** The daemon finishes its credential checks before it
  opens the socket. On userbox, initialization took 801 ms on the first
  connection after boot and 113–144 ms on later connections.

- **Legacy credentials.** A relay that finds a legacy source (a
  `~/.slack-mcp-tokens.json` file, or `SLACK_TOKEN` and `SLACK_COOKIE` in
  its environment) migrates it into the encrypted store before it
  connects. That migration verifies the credentials with Slack, and the
  45-second startup bound starts only after it. Once the encrypted
  profile exists, later relays skip the import. The import deletes a
  legacy JSON file that holds only Slack credentials. Credentials in a
  launcher's environment configuration stay there, and a JSON file that
  holds other settings stays in place. Remove those credentials manually.
  If Slack rejects them, the relay skips writing a profile and later
  relays retry the migration.

## Considered Options

### Keep One Server per Chat

Keeping the existing server would leave every chat running its own token
checks and caches.

### Point Clients at Hosted HTTP Mode

Clients can connect to a Streamable HTTP MCP server by URL, which would
remove the per-chat process entirely. They connect only over TCP, though,
so this needs a localhost port with token authentication and a rewrite of
every client config. It also loses auto-start: if the daemon isn't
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

A second socket could accept newline-delimited JSON-RPC from `socat`.
That would leave no relay to start the daemon, replay the MCP handshake,
coordinate upgrades, or send per-session headers.

### A Cross-Session Rate-Limit Cooldown

When Slack returned 429 to one chat, the daemon briefly made every chat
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

### Measurements on Userbox

| | Chats | Slack processes | Memory (RSS) | Per chat |
| --- | --- | --- | --- | --- |
| Per-chat servers, before | 46 | 138 | 2454 MB | about 53 MB |
| Shared daemon, after a reboot | 19 | 41 | 719 MB | about 34 MB |

In the second row, the daemon is 67 MB plus a 7 MB `bun x` wrapper. Each
chat adds a relay of about 26 MB and a `bunx` launcher of about 7.5 MB.

RSS counts pages shared between processes once in each process, so both
rows overstate real use. Proportional set size (PSS) splits shared pages
between the processes that map them. In a controlled run, five chats plus
the daemon used 56–62 MiB PSS, against 121–124 MiB for five standalone
servers, which is about half.

`initialize` through the relay took 801 ms when the relay had to start the
daemon first, and 113–144 ms once the daemon was running. Before, the
stdio server answered `initialize` only after its startup credential work,
which reaches the network for a legacy migration or a token refresh.

### What Changes for Users

- Existing client configurations still run `bunx …@latest`. That command
  now starts a relay.
- When a chat starts a newer relay, it upgrades the daemon for all
  connected chats. If active calls outlast the 30-second timeout, the
  upgrade waits and the new relay exits. Chats running a pre-5.2
  standalone server keep their version until they restart.

- `mcp_info` reports the mode (`service` or `standalone`), the socket, the
  daemon PID and version, and the relay version.
- Restarting a chat is no longer needed to recover from a daemon crash.
  The relay starts a new daemon on its next request and replays the
  handshake. A write that was in flight when the daemon crashed has an
  unknown outcome, and the chat sees an error for it.

### Costs and Limits

- Each open chat still holds about 34 MB RSS for its relay and launcher,
  mostly the Bun runtime. Each chat still needs its own stdio relay.
- One process failing affects every chat. systemd's `Restart=on-failure`
  and the relay's reconnect cover a crash. Nothing covers a hang. The
  relay's `GET /health` probe only times out, and systemd has no watchdog
  for the daemon, so a hung daemon stays up until someone kills it.
- Without the systemd unit, a detached daemon survives until it is
  killed or the machine reboots. After a crash, nothing restarts it until
  a relay sends its next request; any open relay does that on its own.
- Unix sockets only. Windows users run it under WSL.
- When the unit's entry points into the `bunx` cache under `/tmp` and a
  reboot clears it, the unit uses its `bun x …@latest` fallback, which
  resolves the package again before the daemon starts. That was the case
  on userbox.
- Open follow-ups from review:
  - A redesigned shared 429 backoff.
  - A guarded edit can land at Slack while its HTTP 200 response is lost,
    even with the relay and daemon still connected, so the chat sees a
    failure. The fix is to read the message back before suggesting a
    retry.
  - An old build can replace a newer daemon after a crash.
  - The drain request trusts the version the relay claims.
  - `systemctl restart` can interrupt an upload still running after the
    30-second drain.
  - A race in the detached fallback.
