# Shared Discord MCP Service

## Status

Implemented

## Context

Each MCP client can start its own stdio process. When several clients use
the same Discord profile, they need to share one gateway connection.
The [Slack service](01-slack-shared-service.md) uses a similar design.

## Decision

The default entrypoint is a stdio relay. Each profile has one daemon and one
Discord gateway connection. The relay forwards MCP requests over a private
Unix socket. The daemon creates an independent MCP session for each relay.

Startup and lifetime locks live under the profile's run directory. The
startup lock serializes credential migration and detached startup. The
lifetime lock prevents another shared daemon from logging in.

The private listener exposes readiness and version information and accepts
upgrade drain requests. Drain rejects new work and waits for actual tool
calls to settle, even when a caller disconnects. A timeout reopens the
service. Relays reinitialize after a stale session and report uncertain
outcomes if a response is lost.

## Consequences

Explicit shared HTTP mode uses the same server and client for its TCP and
Unix listeners. Managed HTTP deployments must upgrade their installed
package and restart before accepting Unix socket relays.
