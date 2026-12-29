# Shared Discord MCP Daemon

## Status

Implemented

## Context

Each chat starts its own process to speak MCP over stdio. Chats that use
the same Discord profile need separate MCP sessions but can share a single
Discord Gateway connection. The [Slack MCP daemon](01-slack-mcp-daemon.md)
uses the same relay design.

## Decision

Run one daemon per Discord profile. Each chat starts a stdio relay that
connects to the daemon over a private Unix socket. The daemon keeps one
Discord Gateway connection open and gives each relay its own MCP session.

Two locks in the profile's run directory coordinate startup. The startup
lock lets one relay at a time migrate credentials and start a detached
daemon. The daemon holds the second lock until it exits to prevent a
second daemon from logging in.

The private socket also lets relays check readiness and version. Before
an upgrade, a newer relay asks the old daemon to stop accepting new work.
The daemon waits for active tool calls to finish, even if the caller
disconnects. If the wait times out, the daemon resumes accepting calls
and the upgrade waits.

## Consequences

A relay starts a new MCP session when its old session expires. If the
connection drops before a write returns, the relay reports an unknown
outcome. Check Discord before retrying the write.

In shared HTTP mode, the TCP and Unix listeners share one MCP server and
Discord client. Operators who manage the HTTP process must upgrade the
installed package and restart it before relays can use the Unix socket.
