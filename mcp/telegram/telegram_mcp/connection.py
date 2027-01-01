"""One task per account owns the Telegram connection.

Tool calls never connect, disconnect, or check health. They wait until the
owner says the connection is ready, then send on it. The design and its reasons
are in ``docs/06-telegram-connection-owner.md``.

This module and ``PolicyTelegramClient`` are the only places that touch
Telethon's private attributes. ``tests/test_connection.py`` checks that they
still exist, and ``pyproject.toml`` pins the Telethon minor version.
"""

from __future__ import annotations

import asyncio
import os
import sys
import time
from contextvars import ContextVar
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import TYPE_CHECKING, Any, Awaitable, Callable, Literal, Optional

from telethon import TelegramClient, errors, functions
from telethon.errors import AuthKeyNotFound, InvalidBufferError
from telethon.network import MTProtoSender

from telegram_mcp import call_history
from telegram_mcp.session_store import StoreError, login_required, shell_command

if TYPE_CHECKING:
    from telegram_mcp.request_policy import PolicyTelegramClient

ConnectionState = Literal["connecting", "ready", "offline", "revoked", "stopped"]
VerifyAccount = Callable[[TelegramClient], Awaitable[None]]

# How long a tool call waits for the connection.
CALL_WAIT_SECONDS = 10.0
# How long one answer from Telegram proves that the connection works.
PROOF_SECONDS = 30.0
# How often an idle connection is checked.
IDLE_CHECK_SECONDS = 60.0
CHECK_TIMEOUT_SECONDS = 5.0
# The same limit while a file part is in flight, since the check queues behind it.
TRANSFER_CHECK_TIMEOUT_SECONDS = 30.0
# How long a request may go unanswered before the owner checks the connection.
SLOW_ANSWER_SECONDS = 10.0
CONNECT_TIMEOUT_SECONDS = 20.0
RETRY_SECONDS = 1.0
MAX_RETRY_SECONDS = 30.0
# A connection that fails sooner than this doesn't reset the retry delay.
STABLE_SECONDS = 60.0
CLEANUP_SECONDS = 1.0
# Telegram can forget a key for a moment, so one such reply is not final.
MAX_KEY_NOT_FOUND = 3

# Errors that mean Telegram no longer accepts the login.
LOGIN_ERRORS = (errors.UnauthorizedError, errors.AuthKeyDuplicatedError)


class TelegramConnectionError(Exception):
    """A tool call failed because of the connection.

    It isn't a ``ConnectionError``, so code that repeats a request after one
    can't repeat a request that Telegram may already have applied.
    """

    kind = "connection"
    sent: Literal["no", "unknown"] = "no"


class TelegramOffline(TelegramConnectionError):
    """There was no working connection, so nothing was sent."""

    kind = "offline"


class LoginRevoked(TelegramOffline):
    """Telegram no longer accepts the saved login, so nothing was sent."""

    kind = "login_revoked"


class ConnectionLost(TelegramConnectionError):
    """The connection dropped before the answer to a request that is safe to repeat."""

    kind = "connection_lost"
    sent = "unknown"


class OutcomeUnknown(TelegramConnectionError):
    """The connection dropped before the answer to a request that may have been applied."""

    kind = "outcome_unknown"
    sent = "unknown"


class WrongAccount(StoreError):
    """The saved login belongs to a different account than the profile says."""


def format_connection_error(error: TelegramConnectionError) -> str:
    """Return the JSON tool result for a connection failure."""
    text = call_history.error_json(error.kind, str(error), sent=error.sent)
    return call_history.failed(text, error.kind, error=error)


_SAFE_PREFIXES = (
    "Get",
    "Search",
    "Resolve",
    "Check",
    "SaveFilePart",
    "SaveBigFilePart",
    "UploadMedia",
    "ExportMessageLink",
)
# Sends a button press to a bot.
_UNSAFE = frozenset({"GetBotCallbackAnswerRequest"})


def is_safe_to_repeat(request: object) -> bool:
    """Whether sending ``request`` twice does no harm. Unknown requests don't qualify."""
    requests = request if isinstance(request, (list, tuple)) else [request]
    names = [type(item).__name__ for item in requests]
    return all(name.startswith(_SAFE_PREFIXES) and name not in _UNSAFE for name in names)


def _is_file_part(request: object) -> bool:
    return type(request).__name__ in {
        "GetFileRequest",
        "SaveFilePartRequest",
        "SaveBigFilePartRequest",
    }


@dataclass(eq=False)
class Link:
    """One Telegram connection. It is thrown away when it fails, never repaired."""

    sender: MTProtoSender
    lost: asyncio.Future[None]
    # Wall-clock time, because a monotonic clock stops while a laptop sleeps.
    answered_at: float = field(default_factory=time.time)

    def is_proven(self) -> bool:
        return not self.lost.done() and 0 <= time.time() - self.answered_at < PROOF_SECONDS


# The owner on whose behalf the current task runs. Its requests skip the wait,
# because they are what makes the connection ready.
_acting_owner: ContextVar[Optional["ConnectionOwner"]] = ContextVar(
    "telegram_mcp_acting_owner", default=None
)


def leave_owner_context() -> None:
    """Make the current task's requests wait for the connection like a tool call's.

    Telethon starts message handlers from the owner's tasks, so they inherit
    its context and would otherwise use a connection that may be dead.
    """
    _acting_owner.set(None)


async def _bounded(awaitable: Awaitable[Any], seconds: float) -> Any:
    """Like ``asyncio.wait_for``, but never waits for a cancelled task to finish."""
    task = asyncio.ensure_future(awaitable)
    task.add_done_callback(_ignore_result)
    try:
        done, _ = await asyncio.wait({task}, timeout=seconds)
        if not done:
            raise asyncio.TimeoutError()
        if task.cancelled():
            # Telethon cancels pending requests when it disconnects. Letting
            # that out would cancel the owner task itself.
            raise ConnectionError("Telegram closed the connection")
        return task.result()
    finally:
        task.cancel()


def _ignore_result(future: asyncio.Future[Any]) -> None:
    """Mark an exception as seen, so asyncio doesn't log it."""
    if not future.cancelled():
        future.exception()


def _describe(error: BaseException) -> str:
    if str(error).startswith("Connection to Telegram failed"):
        # Telethon adds its own retry count, which is always 0 here.
        return "couldn't connect"
    # Agents see this, so it never includes the error's own text.
    name = type(error).__name__
    if isinstance(error, errors.FloodWaitError):
        return f"{name}: Telegram asked for a wait of {error.seconds} seconds"
    if isinstance(error, OSError) and error.errno is not None and error.errno > 0:
        return f"{name}: {os.strerror(error.errno)}"
    return name


def _log(text: str) -> None:
    """Print to stderr. A closed stderr must not stop the owner."""
    try:
        print(text, file=sys.stderr)
    except (OSError, ValueError):
        pass


class ConnectionOwner:
    """Keeps one account connected and hands its connection to callers."""

    def __init__(
        self, client: PolicyTelegramClient, label: str, verify: Optional[VerifyAccount] = None
    ) -> None:
        self.label = label
        self.state: ConnectionState = "connecting"
        self.since = time.time()
        self.last_error: Optional[str] = None
        self._error_class: Optional[str] = None
        # Why the login can't be used, once retrying can't help.
        self.refusal: Optional[StoreError] = None
        self.connections = 0
        self._client = client
        self._verify = verify
        self._link: Optional[Link] = None
        self._last_answer: Optional[float] = None
        self._waiting = 0
        self._key_not_found = 0
        self._transfers = 0
        # Whether the last working connection lasted for STABLE_SECONDS.
        self._stable = False
        self._cleanups: set[asyncio.Future[Any]] = set()
        self._task: Optional[asyncio.Task[None]] = None

    # Callers

    async def ready(self) -> Link:
        """Return a working connection within a tool call's time limit."""
        return await self.wait(CALL_WAIT_SECONDS)

    async def wait(self, timeout: Optional[float], *, hurry: bool = True) -> Link:
        """Return a working connection, or raise ``TelegramOffline``.

        ``hurry`` makes the owner check and retry now instead of on its own
        schedule. Background work that can wait passes ``False``.
        """
        loop = asyncio.get_running_loop()
        deadline = None if timeout is None else loop.time() + timeout
        self._waiting += hurry
        try:
            while True:
                self.raise_if_final()
                if self._link is not None and self._link.is_proven():
                    return self._link
                if hurry:
                    self._wake.set()
                left = None if deadline is None else deadline - loop.time()
                if left is not None and left <= 0:
                    reason = f" ({self.last_error})" if self.last_error else ""
                    raise TelegramOffline(
                        f"Telegram is offline{reason}. Nothing was sent. "
                        "The server keeps reconnecting, so try again later."
                    )
                await asyncio.wait({self._changed}, timeout=left)
        finally:
            self._waiting -= hurry

    async def call(self, send: Callable[[MTProtoSender], Awaitable[Any]], request: object) -> Any:
        """Send one request on the current connection. It is never repeated here."""
        link = await self.ready()
        transfer = _is_file_part(request)
        self._transfers += transfer
        answer = asyncio.ensure_future(send(link.sender))
        answer.add_done_callback(_ignore_result)
        try:
            while not (
                await asyncio.wait(
                    {answer, link.lost},
                    timeout=SLOW_ANSWER_SECONDS,
                    return_when=asyncio.FIRST_COMPLETED,
                )
            )[0]:
                # The request may just be slow, so check the connection
                # instead of giving up on the request.
                if time.time() - link.answered_at >= SLOW_ANSWER_SECONDS:
                    self._doubt(link)
        finally:
            # Stops only this request, whether its caller or the link went away.
            answer.cancel()
            self._transfers -= transfer
        if not answer.done() or answer.cancelled():
            raise self._lost(request)
        error = answer.exception()
        if error is None or isinstance(error, errors.RPCError):
            link.answered_at = time.time()
        if error is None:
            return answer.result()
        if isinstance(error, LOGIN_ERRORS):
            # The owner decides whether the login is really gone.
            self._doubt(link)
        elif not isinstance(error, (errors.RPCError, TelegramConnectionError)) and (
            isinstance(error, (OSError, EOFError, BufferError)) or not link.sender.is_connected()
        ):
            self._doubt(link)
            raise self._lost(request) from error
        raise error

    def acts_for_current_task(self) -> bool:
        return _acting_owner.get() is self

    def info(self) -> dict[str, Any]:
        """Describe the connection for ``mcp_info``."""

        def utc(at: Optional[float]) -> Optional[str]:
            if at is None:
                return None
            return datetime.fromtimestamp(at, timezone.utc).isoformat(timespec="seconds")

        answered = self._link.answered_at if self._link is not None else 0
        return {
            "state": self.state,
            "since": utc(self.since),
            "lastAnswer": utc(answered or self._last_answer),
            "lastError": self.last_error,
            "reconnects": max(self.connections - 1, 0),
        }

    # Lifecycle

    def start(self) -> None:
        self._wake = asyncio.Event()
        self._changed: asyncio.Future[None] = asyncio.get_running_loop().create_future()
        self._task = asyncio.create_task(self._run())
        self._task.add_done_callback(self._ended)

    async def stop(self) -> None:
        """Refuse new calls, fail waiting ones, and close within a second or two."""
        if self._task is None:
            return
        if self.state != "revoked":
            self._set_state("stopped")
        self._task.cancel()
        await asyncio.wait({self._task}, timeout=CLEANUP_SECONDS)
        try:
            # Closes media connections, then saves and closes the session.
            await _bounded(self._client.disconnect(), CLEANUP_SECONDS)
        except Exception as error:
            _log(f"Telegram cleanup failed ({type(error).__name__})")

    def _ended(self, task: asyncio.Task[None]) -> None:
        """Report an owner task that ended by mistake, so callers don't wait for it."""
        if self.state in ("revoked", "stopped"):
            return
        error = None if task.cancelled() else task.exception()
        self.last_error = "cancelled" if error is None else _describe(error)
        self._error_class = None if error is None else type(error).__name__
        self._set_state("stopped")

    # The owner task

    async def _run(self) -> None:
        _acting_owner.set(self)
        delay = RETRY_SECONDS
        while True:
            floor = 0.0
            connections = self.connections
            try:
                await self._connect_and_watch()
            except Exception as error:
                self.last_error = _describe(error)
                self._error_class = type(error).__name__
                if self._is_final(error):
                    wrong = isinstance(error, WrongAccount)
                    self.refusal = error if wrong else login_required(self.label)
                    self._set_state("revoked")
                    return
                if isinstance(error, InvalidBufferError) and error.code == 429:
                    floor = MAX_RETRY_SECONDS
                elif isinstance(error, errors.FloodWaitError):
                    # Asking again sooner can make Telegram extend the wait.
                    floor = error.seconds
            if self.connections > connections and self._stable:
                delay = RETRY_SECONDS
            self._set_state("offline")
            await self._pause(delay, floor)
            delay = min(delay * 2, MAX_RETRY_SECONDS)

    async def _connect_and_watch(self) -> None:
        """Open one connection and keep it until it fails. Returns only by raising."""
        loop = asyncio.get_running_loop()
        await self._stop_telethon_loops()
        link = Link(self._new_sender(), loop.create_future())
        # An answer that Telethon can't read makes it disconnect. If catching up
        # caused the last failure, doing it at once would only repeat that.
        catch_up_delay = 0.0 if self._stable else STABLE_SECONDS
        ready_at = None
        catch_up = None
        self._client._sender = link.sender
        try:
            await _bounded(self._log_in(), CONNECT_TIMEOUT_SECONDS)
            link.answered_at = time.time()
            ready_at = loop.time()
            self._link = link
            self.connections += 1
            self._key_not_found = 0
            self._set_state("ready")
            if self.connections > 1:
                # Ask for the messages that arrived while there was no connection.
                catch_up = asyncio.ensure_future(self._catch_up(catch_up_delay))
            await self._watch(link)
        finally:
            if ready_at is not None:
                self._stable = loop.time() - ready_at >= STABLE_SECONDS
            if catch_up is not None:
                catch_up.cancel()
            if self._link is link:
                self._last_answer = link.answered_at or self._last_answer
                self._link = None
            link.lost.set_result(None)
            self._discard(link.sender)

    async def _log_in(self) -> None:
        await self._client.connect()
        await self._check_login(self._client._sender)
        if self._verify is not None:
            await self._verify(self._client)
            self._verify = None

    async def _catch_up(self, delay: float) -> None:
        await asyncio.sleep(delay)
        await self._client.catch_up()

    async def _check_login(self, sender: MTProtoSender) -> None:
        """Confirm that Telegram answers and still accepts the login.

        This skips Telethon's request layer, which answers a repeated flood wait
        by itself and retries server errors, so neither would reach the owner.
        """
        try:
            await sender.send(functions.updates.GetStateRequest())
        except errors.RPCError as error:
            # Any other refusal is an answer too.
            if isinstance(error, LOGIN_ERRORS):
                raise

    async def _watch(self, link: Link) -> None:
        """Return only by raising, when the connection stops working."""
        closed = asyncio.ensure_future(link.sender.disconnected)
        closed.add_done_callback(_ignore_result)
        try:
            while True:
                self._wake.clear()
                doubted = link.answered_at == 0
                if link.is_proven() or not (self._waiting or doubted):
                    wake = asyncio.ensure_future(self._wake.wait())
                    try:
                        await asyncio.wait(
                            {closed, wake},
                            timeout=IDLE_CHECK_SECONDS,
                            return_when=asyncio.FIRST_COMPLETED,
                        )
                    finally:
                        wake.cancel()
                if closed.done():
                    raise closed.exception() or ConnectionError("Telegram closed the connection")
                if link.is_proven():
                    continue
                asked = time.time()
                limit = CHECK_TIMEOUT_SECONDS
                if self._transfers:
                    limit = TRANSFER_CHECK_TIMEOUT_SECONDS
                try:
                    await _bounded(self._check_login(link.sender), limit)
                except asyncio.TimeoutError:
                    # A large upload can hold the check back, but its own
                    # answers prove the connection.
                    if link.answered_at < asked:
                        raise ConnectionError("Telegram stopped answering") from None
                else:
                    link.answered_at = time.time()
                self._notify()
        finally:
            closed.cancel()

    async def _pause(self, delay: float, floor: float) -> None:
        """Wait before the next attempt, for less time while a caller is waiting."""
        loop = asyncio.get_running_loop()
        started = loop.time()
        while True:
            self._wake.clear()
            wait = min(delay, RETRY_SECONDS) if self._waiting else delay
            left = started + max(wait, floor) - loop.time()
            if left <= 0:
                return
            try:
                await asyncio.wait_for(self._wake.wait(), left)
            except asyncio.TimeoutError:
                pass
            else:
                # Callers set the event on every loop, so don't spin on it.
                await asyncio.sleep(min(left, 0.1))

    def _is_final(self, error: Exception) -> bool:
        """Whether retrying can't help, because the login itself is gone or wrong."""
        if isinstance(error, AuthKeyNotFound) or (
            isinstance(error, InvalidBufferError) and error.code == 404
        ):
            self._key_not_found += 1
            return self._key_not_found >= MAX_KEY_NOT_FOUND
        return isinstance(error, (*LOGIN_ERRORS, WrongAccount))

    # Helpers

    def _new_sender(self) -> MTProtoSender:
        client = self._client
        if client.session is None:
            raise ConnectionError("The Telegram session is closed")
        return MTProtoSender(
            client.session.auth_key,
            loggers=client._log,
            retries=0,
            delay=0,
            auto_reconnect=False,
            connect_timeout=client._timeout,
            auth_key_callback=client._auth_key_callback,
            updates_queue=client._updates_queue,
        )

    async def _stop_telethon_loops(self) -> None:
        """Stop the last connection's background loops before they see the next one."""
        loops = {
            loop
            for loop in (self._client._updates_handle, self._client._keepalive_handle)
            if loop is not None and not loop.done()
        }
        for loop in loops:
            loop.cancel()
        if loops:
            await asyncio.wait(loops, timeout=CLEANUP_SECONDS)

    def _discard(self, sender: MTProtoSender) -> None:
        """Drop a connection without waiting, since closing a dead one can hang."""
        writer = getattr(sender._connection, "_writer", None)
        if writer is not None:
            writer.transport.abort()
        cleanup = asyncio.ensure_future(sender.disconnect())
        self._cleanups.add(cleanup)
        cleanup.add_done_callback(self._cleanups.discard)
        cleanup.add_done_callback(_ignore_result)

    def _doubt(self, link: Link) -> None:
        """Have the owner check the connection before anyone else uses it."""
        self._last_answer = link.answered_at or self._last_answer
        link.answered_at = 0
        self._wake.set()

    def _lost(self, request: object) -> TelegramConnectionError:
        if is_safe_to_repeat(request):
            return ConnectionLost(
                "The Telegram connection dropped before the answer. It is safe to try again."
            )
        return OutcomeUnknown(
            "The Telegram connection dropped before the answer. This may have gone through, "
            "so check before trying again."
        )

    def raise_if_final(self) -> None:
        if self.state == "revoked":
            raise LoginRevoked(f"Nothing was sent. {self.refusal}")
        if self.state == "stopped" or self._task is None:
            reason = f" ({self.last_error})" if self.last_error else ""
            raise TelegramOffline(
                f"The Telegram connection is stopped{reason}. Nothing was sent. "
                f"Ask the user to run this in a terminal: {shell_command('restart')}"
            )

    def _set_state(self, state: ConnectionState) -> None:
        if state != self.state:
            self.state = state
            self.since = time.time()
            detail = f" ({self.last_error})" if state in ("offline", "revoked") else ""
            _log(f"Telegram account '{self.label}': {state}{detail}")
            history = call_history.current()
            if history is not None and state != "connecting":
                history.connection(self.label, state, self._error_class if detail else None)
        self._notify()

    def _notify(self) -> None:
        """Wake every caller in ``ready`` to look at the state again."""
        self._changed.set_result(None)
        self._changed = asyncio.get_running_loop().create_future()
