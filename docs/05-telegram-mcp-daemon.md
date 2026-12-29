# Shared Telegram MCP Daemon

## Status

Implemented

## Context

Telegram allows one live connection per saved login. A server process for each
agent either signs in again or competes for that connection. Agents that share a
login also need to share its rate limits and call history. The
[Slack](01-slack-mcp-daemon.md) and [Discord](02-discord-mcp-daemon.md) MCP
servers already run as one daemon with a small client per agent.

## Decision

Run one daemon per `BOKU_HOME`. There is no per-agent server and no read-only
mode. Command `telegram-mcp` is the client. It speaks MCP over stdio, connects to
the daemon over a private Unix socket, and starts the daemon if none is running.

**Login.** The daemon reads encrypted profiles only. If a launcher still passes a
plaintext login, the first start imports it into the encrypted store. A missing
or revoked login reaches the agent as an error with the `login` command to run.

**Starting.** File `mcp-start.lock` lets one client at a time start or upgrade
the daemon. The daemon holds `mcp-http.lock` until it exits. A client that finds
the second lock taken and no socket waits, because the daemon is starting or
stopping. If systemd runs the daemon for this `BOKU_HOME`, clients start it only
through systemd.

**Isolation.** A detached daemon outlives the agent that started it and serves
all the others. It starts in its own private run directory with a short list of
environment variables, which leaves out `PYTHONPATH`. A file named `json.py` in
an agent's project cannot run inside the process that holds the login.

**Upgrading.** The daemon answers `GET /health` with its version and accounts. A
newer client sends `POST /drain`. An idle daemon refuses new requests and exits.
A daemon with a running tool call declines, because waiting would hold up every
other agent. The client then uses it as it is, and a later client asks again.
Clients never downgrade a daemon. They do not replace one that another service
manager runs, or one with proxy or device settings that they lack.

**Stopping.** On a signal, the daemon waits up to 30 seconds for running calls.
Commands `stop` and `restart` kill it only after it fails to answer `/health`
twice in a row, which takes about 10 seconds.

**Reconnecting.** The client keeps the MCP handshake. When the daemon restarts,
the client opens a session with the new one and repeats the handshake. It sends a
request again only if the daemon refused it before running it. For a tool call
that may have run, the agent gets an error that says the outcome is unknown. The
client remembers the daemon's accounts. It starts a replacement with the same
ones, and sends nothing to a daemon that serves others, because an agent that
chose a chat in one account must not continue in another.

**Replacing a daemon that can't answer.** At startup, the daemon writes what
`/health` reports to the private file `run/daemon.json`: its version, PID,
accounts, and the names of its connection settings, never their values. After a
crash or a hang, clients and `restart` read the file, so that the replacement
keeps the accounts and does not connect without the proxy. Command `stop` deletes
it. Both commands hold `mcp-start.lock`, so a waiting agent cannot start the old
accounts again in between. They signal the PID that the kernel reports for the
socket. If the socket's queue is full, they use the PID in the file after
checking that this process has the daemon's lock file open.

**Waiting for messages.** Each agent session has its own inbox. An agent that
reads a new message does not take it from another agent. Chats are kept per
Telegram account.

**Telegram connection.** One check or reconnect runs at a time for each account.
Before it reconnects, the check gives other running requests 15 seconds to show
that the connection works, so a slow check does not cut off an upload.

## Consequences

The accounts, proxy, and device settings belong to the daemon. They come from
the client that starts it or from the systemd unit. A client that asks for other
accounts gets an error.

A daemon from before 3.2.0 has no `/health`. Clients use it and ask the user to
restart it once. Its accounts are unknown, so agents that were connected to it
must reconnect after that.

An agent does not receive the messages that arrive while the daemon restarts.

Native Windows has no daemon. Use WSL.
