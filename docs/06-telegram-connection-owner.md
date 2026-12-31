# Telegram Connection Owner

## Context

The shared `telegram-mcp` service holds one Telegram connection per account and
serves every chat on the machine. Until version 3.0.3, each tool call checked
that connection and could close and reopen it.

When the connection was down and two calls arrived a few milliseconds apart, the
second call closed the connection that the first was opening. Telethon then
reported that it was connected while it held no connection, and reconnecting did
nothing. Telegram stayed broken for every chat until someone restarted the
service. Issue Unique-Divine/jiyuu#2048 has the incident, the logs, and a
reproduction.

## Decision

One background task per account owns the connection. Tool calls wait until it is
ready and never connect, disconnect, or check health.

```text
tool calls ──> wait for "ready" ──> send on the current connection
                     ^
owner task:  connect -> check login -> ready -> watch -> connection lost
                ^                                             |
                └── drop the old one, wait 1 to 30 seconds <──┘
```

1. **One owner per account.** Class `ConnectionOwner` in module
   `telegram_mcp/connection.py` is the only code that connects.
2. **A failed connection is never reused.** The owner builds a new
   `MTProtoSender` each time and aborts the old one's socket without waiting.
   Late cleanup can only touch the discarded one. Telethon's own automatic
   reconnect is off for this connection.
3. **"Ready" means that Telegram answered in the last 30 seconds.** Any answer
   counts. Without a recent one, the owner asks for the update state, which also
   confirms the login. The age uses wall-clock time, because a monotonic clock
   stops while a laptop sleeps. If a request goes unanswered for 10 seconds, the
   owner checks the connection at once. It doesn't cut off a request that is only
   slow. The check may take 5 seconds, or 30 while a file part is in flight,
   because it queues behind that part.
4. **The owner reconnects by itself.** It retries until the network returns, with
   delays from 1 to 30 seconds. While a call is waiting, it retries every second.
   After a reconnect it asks Telegram for the messages it missed. If Telegram
   asks for a wait during login, the owner waits that long before it retries.
   The delay resets only after a connection has lasted a minute.

Method `PolicyTelegramClient._call` applies the wait. Every request on the main
connection passes through it, including those from the fill worker and from
Telethon's higher-level methods.

## What a Tool Call Gets

| Situation | Result |
| --- | --- |
| The connection is being replaced | The call waits, then works |
| Telegram is unreachable for 10 seconds | `offline`: Nothing was sent |
| The connection drops during a read or a file upload part | `connection_lost`: Safe to try again |
| The connection drops during any other request | `outcome_unknown`: It may have gone through |
| The login was revoked, or belongs to another account | `login_revoked`, at once |

The server never repeats a request after its connection drops. A request counts
as safe to try again only if its type is known to be a read or a file upload
part. Everything else counts as a possible write.

## Weak Points and Their Answers

- **Telethon's private attributes:** The owner replaces the client's sender,
  which has no public API. The package pins the Telethon minor version, and a
  test checks every private name in use. Only `connection.py` and
  `PolicyTelegramClient` touch them.
- **A temporary error that looks like a revoked login:** The owner stops only
  when its own check gets an unauthorized error, when Telegram reports a
  duplicated key, or after three "key not found" replies in a row. It retries
  after every other error.
- **An owner that dies silently:** It records every error and tries again. If a
  bug ends the task anyway, calls fail at once and say to restart the server.
- **An update that Telethon can't read:** Telethon disconnects when that happens,
  so asking for missed messages could cause the next failure. If the last
  connection lasted less than a minute, the owner waits a minute before asking.
- **Tools that skip failed lookups:** They used to treat an outage as a missing
  user or chat. They stop and report the outage instead.
- **Telethon's update and keepalive loops:** `connect()` starts new ones without
  stopping the old ones, so the owner stops those first.
- **Requests from message handlers:** Handlers start from the owner's own tasks,
  whose requests skip the wait. They call `leave_owner_context()` first.
- **Moving to another data center:** Telethon would delete the saved key and
  reconnect from the caller's task. The server refuses and reports it.

## Alternatives

- **A lock around the reconnect:** This fixes simultaneous calls and is about ten
  lines. A connection that takes more than three seconds to close can still break
  its replacement, a reconnect still cancels other callers' requests, and nothing
  reconnects until a call arrives.
- **A queue for every request:** One slow request would hold up every chat. Only
  connecting has to happen one at a time.
- **Exiting so that systemd restarts the service:** This interrupts every chat's
  running calls.
- **A lower-level MTProto client:** This would remove the dependency on
  Telethon's private attributes. It is a larger change, worth another look if
  Telethon updates keep breaking this module.

## Consequences

- The daemon starts and serves while Telegram is offline, so callers see the
  reason. It exits at startup only if Telegram rejects every login. Otherwise it
  runs, and calls for a rejected login report the command to log in again.
- Tool `mcp_info` reports each account's connection state, last answer, last
  error, and reconnect count.
- More calls can end in `outcome_unknown`, because Telethon no longer resends
  pending requests after it reconnects.
- A file transfer that is running when the connection drops fails with
  `connection_lost`. Telethon used to resend the pending part. Between parts, a
  download continues on the new connection.
- An idle connection sends one small check per minute.
- Nothing restarts a process whose event loop is frozen.
