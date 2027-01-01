"""Connect one MCP client on stdio to the shared Telegram MCP daemon.

The client keeps the MCP handshake, so it can open a new session when the
daemon restarts. It never sends a tool call twice: once a call may have reached
the daemon, a lost reply is reported as an unknown outcome.
"""

import asyncio
from collections.abc import AsyncIterator, Callable
from dataclasses import dataclass, field
import json
import logging
import os
from pathlib import Path
import signal
import sys
import threading
import time
from typing import Any
from uuid import uuid4

import httpx
from httpx_sse import EventSource

from .call_history import AGENT_HEADER
from .client_identity import ACCOUNT_HEADER
from .daemon import START_TIMEOUT, Status, check_socket, connect_or_start, http_client
from .install_guard import UnsafeInstallationError, assert_safe_distribution
from .migrate import ignored_logins, inherited_settings
from .session_store import State, StoreError, shell_command

CLOSE_TIMEOUT = 0.6
# The daemon pings every 15 seconds, even while a call runs.
SILENCE_TIMEOUT = 300.0
ATTEMPTS = 3
OUTCOME_UNKNOWN = (
    "Telegram MCP lost its daemon while this call was running, so its outcome is unknown. "
    "It was not sent again. Check Telegram before retrying."
)

Json = dict[str, Any]


class Refused(Exception):
    """The daemon did not take the request, so sending it again is safe."""


class ReplyLost(Exception):
    """The daemon may have run the request."""


@dataclass(eq=False)
class Session:
    """One MCP session with the daemon."""

    http: httpx.AsyncClient
    socket: Path
    headers: dict[str, str] = field(default_factory=dict)
    initialize_reply: Json = field(default_factory=dict)
    events: asyncio.Task[None] | None = None
    # Exchanges in progress. Opening the session counts as the first one.
    active: int = 1


@dataclass(eq=False)
class Call:
    cancelled: bool = False
    session: Session | None = None


async def _messages(response: httpx.Response) -> AsyncIterator[Json]:
    if response.headers.get("content-type", "").startswith("text/event-stream"):
        async for event in EventSource(response).aiter_sse():
            if event.data:
                yield json.loads(event.data)
    elif body := await response.aread():
        yield json.loads(body)


class Relay:
    def __init__(self, write: Callable[[Json], None], stop: Callable[[int], None]):
        self.write = write
        self.stop = stop
        self.initialize: Json | None = None
        self.initialized: Json | None = None
        self.daemon: Status | None = None
        """The daemon of the latest session. A replacement keeps its accounts and proxy."""
        self.notice: str | None = None
        self.account = ""
        """The account that this client's configuration names first."""
        # Claude Code gives its MCP servers and its shell the same chat ID, so
        # `telegram-mcp logs --self` can find this chat's calls.
        self.agent_id = os.environ.get("CLAUDE_CODE_SESSION_ID") or str(uuid4())
        self.connecting: asyncio.Task[Session] | None = None
        self.sessions: set[Session] = set()
        self.current: Session | None = None
        self.calls: dict[str | int, Call] = {}
        # The daemon numbers its own requests per session. Give them IDs that
        # stay unique across sessions, so a late reply can't answer another one.
        self.daemon_requests: dict[str, tuple[Session, str | int]] = {}
        self.request_count = 0
        # Holds back later messages until the handshake is done.
        self.handshake = asyncio.Lock()
        self.tasks: set[asyncio.Task[None]] = set()

    def receive(self, line: bytes) -> None:
        """Handle one line from the MCP client."""
        if not line.strip():
            return
        try:
            message = json.loads(line)
            if not isinstance(message, dict) or message.get("jsonrpc") != "2.0":
                raise ValueError
        except ValueError:
            self._reply_error(None, "Invalid JSON-RPC input", code=-32700)
            return
        task = asyncio.create_task(self._handle(message))
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    def _reply_error(self, message_id: Any, text: str, code: int = -32000) -> None:
        self.write({"jsonrpc": "2.0", "id": message_id, "error": {"code": code, "message": text}})

    async def _handle(self, message: Json) -> None:
        method, message_id = message.get("method"), message.get("id")
        if method == "notifications/cancelled":
            await self._cancel(message)
        elif method is None:
            await self._answer_daemon(message)
        elif method == "initialize" and self.initialize is None:
            self.initialize = message
            async with self.handshake:
                await self._first_connect(message)
        elif message_id is None:
            async with self.handshake:
                if method == "notifications/initialized":
                    self.initialized = message
            try:
                await self._send(message, Call())
            except (StoreError, Refused, ReplyLost):
                pass  # A notification has no reply to carry the error.
        else:
            call = self.calls[message_id] = Call()
            try:
                async with self.handshake:
                    pass
                await self._send(message, call)
            except StoreError as error:
                if not call.cancelled:
                    self._reply_error(message_id, str(error))
            except Exception:
                # ReplyLost, or a defect here. The MCP client must get a reply
                # either way, or its agent waits forever.
                if not call.cancelled:
                    self._reply_error(message_id, OUTCOME_UNKNOWN)
            finally:
                if self.calls.get(message_id) is call:
                    del self.calls[message_id]

    async def _first_connect(self, message: Json) -> None:
        try:
            session = await self._session()
        except StoreError as error:
            print(error, file=sys.stderr)
            self._reply_error(message.get("id"), str(error))
            self.stop(1)
            return
        reply = session.initialize_reply
        result = dict(reply["result"])
        # The tools can change when a newer daemon replaces this one.
        capabilities = dict(result.get("capabilities") or {})
        capabilities["tools"] = {**(capabilities.get("tools") or {}), "listChanged": True}
        result["capabilities"] = capabilities
        notices = [text for text in (self.notice, ignored_logins()) if text]
        for text in notices:
            print(text, file=sys.stderr)
        accounts = self.daemon.accounts if self.daemon else None
        if accounts:
            current = self.account if self.account in accounts else accounts[0]
            notices.append(
                f"Loaded Telegram accounts: {', '.join(accounts)}. This connection uses {current} "
                "unless a call names another one in `account`."
            )
        result["instructions"] = "\n\n".join(
            text for text in (result.get("instructions"), *notices) if text
        )
        self.write({**reply, "result": result})

    async def _cancel(self, message: Json) -> None:
        call = self.calls.get((message.get("params") or {}).get("requestId"))
        if call is None:
            return
        # A call that is still waiting for a session is never sent.
        call.cancelled = True
        if call.session is not None:
            try:
                await self._exchange(call.session, message, Call())
            except (StoreError, Refused, ReplyLost):
                pass

    async def _answer_daemon(self, message: Json) -> None:
        session, original_id = self.daemon_requests.pop(message.get("id"), (None, None))
        if session is not None:
            try:
                await self._exchange(session, {**message, "id": original_id}, Call())
            except (StoreError, Refused, ReplyLost):
                pass  # The daemon that asked is gone.

    async def _send(self, message: Json, call: Call) -> None:
        for attempt in range(ATTEMPTS):
            session = await self._session()
            if call.cancelled:
                return
            if attempt and message is self.initialized:
                return  # The new session's handshake included it.
            call.session = session
            try:
                await self._exchange(session, message, call)
                return
            except Refused:
                pass
            except ReplyLost:
                if message["method"] == "tools/call":
                    raise
            finally:
                call.session = None
        raise StoreError(
            "The Telegram MCP daemon keeps restarting, and this request was not sent. "
            f"Ask the user to run: {shell_command('status')}"
        )

    async def _exchange(self, session: Session, message: Json, call: Call) -> None:
        """Send one message and pass its replies to the MCP client."""
        session.active += 1
        try:
            await self._post(session, message, call)
        except (Refused, ReplyLost):
            self._leave(session)
            raise
        finally:
            session.active -= 1
            await self._close_if_unused(session)

    async def _post(self, session: Session, message: Json, call: Call) -> None:
        if not check_socket(session.socket):
            raise Refused
        try:
            async with session.http.stream(
                "POST", "/mcp", content=json.dumps(message), headers=session.headers
            ) as response:
                self._check_response(response)
                async for reply in _messages(response):
                    if "method" not in reply and reply.get("id") == message.get("id"):
                        if not call.cancelled:
                            self.write(reply)
                        return
                    if not call.cancelled:
                        self._from_daemon(session, reply)
        except (httpx.ConnectError, httpx.ConnectTimeout):
            raise Refused from None
        except (httpx.HTTPError, ValueError):
            raise ReplyLost from None
        if "method" in message and "id" in message:
            raise ReplyLost

    def _check_response(self, response: httpx.Response) -> None:
        if response.status_code in (404, 503):
            # The session is gone or the daemon is stopping.
            raise Refused
        if response.status_code == 421:
            raise StoreError(
                "The running Telegram MCP daemon is too old for this client. "
                f"Ask the user to run: {shell_command('restart')}"
            )
        if response.status_code >= 500:
            raise ReplyLost
        if not response.is_success:
            raise StoreError(
                f"The Telegram MCP daemon rejected the request (HTTP {response.status_code})"
            )

    def _from_daemon(self, session: Session, message: Json) -> None:
        if "method" in message and "id" in message:
            self.request_count += 1
            request_id = f"telegram-daemon-{self.request_count}"
            self.daemon_requests[request_id] = (session, message["id"])
            message = {**message, "id": request_id}
        self.write(message)

    async def _session(self) -> Session:
        """The current session, connecting first if there is none."""
        if self.initialize is None:
            raise StoreError("Telegram MCP needs an initialize request first")
        if self.connecting is None:
            self.connecting = asyncio.create_task(self._connect(self.initialize))
        connecting = self.connecting
        try:
            return await asyncio.shield(connecting)
        except Exception as error:
            if self.connecting is connecting:
                self.connecting = None
            if isinstance(error, StoreError):
                raise
            detail = error if isinstance(error, OSError) else type(error).__name__
            raise StoreError(
                f"Telegram MCP could not start or reach its daemon ({detail})"
            ) from None

    async def _connect(self, initialize: Json) -> Session:
        # Here rather than at startup, so that the agent sees what is wrong.
        state = State.discover()
        self.account = next(iter(inherited_settings()[0]), "")
        deadline = time.monotonic() + START_TIMEOUT
        while True:
            daemon, self.notice = await connect_or_start(state, deadline, self.daemon)
            session = Session(http_client(state.mcp_socket), state.mcp_socket)
            session.http.timeout = httpx.Timeout(SILENCE_TIMEOUT, connect=5)
            self.sessions.add(session)
            try:
                await self._open(session, initialize)
                break
            except (Refused, ReplyLost):
                await self._close(session)
                if time.monotonic() >= deadline:
                    raise StoreError("Timed out connecting to the Telegram MCP daemon") from None
                await asyncio.sleep(0.05)
            except BaseException:
                await self._close(session)
                raise
        if self.daemon is not None and self.daemon.version != daemon.version:
            self.write({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
        self.daemon = daemon
        self.current = session
        session.active -= 1
        for old in list(self.sessions):
            await self._close_if_unused(old)
        return session

    async def _open(self, session: Session, initialize: Json) -> None:
        session.headers = {
            "accept": "application/json, text/event-stream",
            "content-type": "application/json",
            ACCOUNT_HEADER: self.account,
            AGENT_HEADER: self.agent_id,
        }
        try:
            async with session.http.stream(
                "POST", "/mcp", content=json.dumps(initialize), headers=session.headers
            ) as response:
                self._check_response(response)
                session_id = response.headers.get("mcp-session-id")
                async for reply in _messages(response):
                    if reply.get("id") == initialize["id"]:
                        session.initialize_reply = reply
                        break
        except (httpx.ConnectError, httpx.ConnectTimeout):
            raise Refused from None
        except (httpx.HTTPError, ValueError):
            raise ReplyLost from None
        result = session.initialize_reply.get("result")
        if not session.initialize_reply:
            raise ReplyLost
        if not session_id or not isinstance(result, dict):
            raise StoreError("The Telegram MCP daemon rejected the MCP handshake")
        session.headers["mcp-session-id"] = session_id
        session.headers["mcp-protocol-version"] = str(result.get("protocolVersion"))
        if self.initialized is not None:
            await self._exchange(session, self.initialized, Call())
        opened = asyncio.Event()
        session.events = asyncio.create_task(self._listen(session, opened))
        await opened.wait()

    async def _listen(self, session: Session, opened: asyncio.Event) -> None:
        """Pass on what the daemon sends by itself, such as a request for MCP roots."""
        try:
            async with session.http.stream("GET", "/mcp", headers=session.headers) as response:
                self._check_response(response)
                opened.set()
                async for message in _messages(response):
                    self._from_daemon(session, message)
        except (httpx.HTTPError, ValueError, StoreError, Refused, ReplyLost):
            pass
        finally:
            opened.set()
            self._leave(session)

    def _leave(self, session: Session) -> None:
        """Make the next request open a new session. Exchanges on this one keep running."""
        if self.current is session:
            self.current = self.connecting = None

    async def _close_if_unused(self, session: Session) -> None:
        if session is not self.current and not session.active:
            await self._close(session)

    async def _close(self, session: Session) -> None:
        if session not in self.sessions:
            return
        self.sessions.discard(session)
        for request_id, (owner, _) in list(self.daemon_requests.items()):
            if owner is session:
                del self.daemon_requests[request_id]
        if "mcp-session-id" in session.headers:
            try:
                await session.http.delete("/mcp", headers=session.headers, timeout=0.5)
            except httpx.HTTPError:
                pass  # The daemon may already have dropped the session.
        if session.events is not None:
            # Let the stream finish first. Closing it twice raises an error.
            session.events.cancel()
            await asyncio.wait([session.events])
        await session.http.aclose()

    async def close(self) -> None:
        """End the sessions, so the daemon drops their state now."""
        for task in (*self.tasks, *([self.connecting] if self.connecting else [])):
            task.cancel()
        closing = [asyncio.create_task(self._close(session)) for session in self.sessions]
        if closing:
            await asyncio.wait(closing, timeout=CLOSE_TIMEOUT)


def _read_stdin(loop: asyncio.AbstractEventLoop, lines: "asyncio.Queue[bytes | None]") -> None:
    buffered = b""
    try:
        while chunk := os.read(0, 65536):
            *complete, buffered = (buffered + chunk).split(b"\n")
            for line in complete:
                loop.call_soon_threadsafe(lines.put_nowait, line)
        if buffered:
            loop.call_soon_threadsafe(lines.put_nowait, buffered)
    finally:
        loop.call_soon_threadsafe(lines.put_nowait, None)


async def _run() -> int:
    loop = asyncio.get_running_loop()
    lines: asyncio.Queue[bytes | None] = asyncio.Queue()
    code = 0

    def stop(status: int = 0) -> None:
        nonlocal code
        code = status
        lines.put_nowait(None)

    def write(message: Json) -> None:
        try:
            sys.stdout.buffer.write(json.dumps(message).encode() + b"\n")
            sys.stdout.buffer.flush()
        except BrokenPipeError:
            stop()

    for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        loop.add_signal_handler(signum, stop)
    # A thread, because asyncio can't read a redirected file. It is a daemon
    # thread, because nothing can interrupt a blocked read.
    threading.Thread(target=_read_stdin, args=(loop, lines), daemon=True).start()
    relay = Relay(write, stop)
    while (line := await lines.get()) is not None:
        relay.receive(line)
    await relay.close()
    return code


def run_client() -> None:
    # Transport errors can contain request or response bodies.
    logging.disable(logging.CRITICAL)
    if code := asyncio.run(_run()):
        raise SystemExit(code)


def main() -> None:
    print("telegram-mcp-bridge is deprecated. Use telegram-mcp.", file=sys.stderr)
    try:
        assert_safe_distribution()
        run_client()
    except (StoreError, UnsafeInstallationError) as error:
        raise SystemExit(str(error)) from None


if __name__ == "__main__":
    main()
