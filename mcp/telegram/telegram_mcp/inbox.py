"""Incoming private messages, tracked separately for each MCP session.

Every agent shares the daemon's Telegram connection, so each session gets its
own inbox. One agent consuming a message must not hide it from another.
"""

import asyncio
from collections import Counter
from collections.abc import AsyncGenerator
from contextlib import asynccontextmanager
from dataclasses import dataclass
import time


@dataclass
class Burst:
    """The messages from one chat that the session has not consumed yet."""

    name: str
    username: str | None
    first_ts: float
    last_ts: float
    first_id: int
    last_id: int
    count: int = 1


class Inbox:
    def __init__(self) -> None:
        # Two accounts can share a chat ID, so the account label is in the key.
        self.chats: dict[tuple[str, int], Burst] = {}
        self.received: Counter[str] = Counter()
        self.reported: Counter[str] = Counter()
        """``received`` for each account when this session last heard about new messages."""
        self._changed = asyncio.Event()

    @property
    def stopping(self) -> bool:
        return _stopping

    def chats_of(self, account: str) -> dict[int, Burst]:
        return {chat: burst for (label, chat), burst in self.chats.items() if label == account}

    async def wait(self, timeout: float) -> None:
        """Return on the next message, after ``timeout``, or when the daemon is stopping."""
        self._changed.clear()
        try:
            await asyncio.wait_for(self._changed.wait(), timeout)
        except asyncio.TimeoutError:
            pass


_open: set[Inbox] = set()
_stopping = False


@asynccontextmanager
async def session_inbox(_server: object) -> AsyncGenerator[Inbox, None]:
    """FastMCP lifespan. The MCP SDK enters it once per session and exits when it ends."""
    inbox = Inbox()
    _open.add(inbox)
    try:
        yield inbox
    finally:
        _open.discard(inbox)


def record(account: str, chat_id: int, message_id: int, name: str, username: str | None) -> None:
    """Add one incoming message to every open session's inbox."""
    now = time.time()
    for inbox in _open:
        burst = inbox.chats.get((account, chat_id))
        if burst is None:
            inbox.chats[account, chat_id] = Burst(name, username, now, now, message_id, message_id)
        else:
            burst.last_ts = now
            burst.last_id = message_id
            burst.count += 1
        inbox.received[account] += 1
        inbox._changed.set()


def set_stopping(stopping: bool) -> None:
    """End waits early so they don't hold up a daemon that wants to stop."""
    global _stopping
    _stopping = stopping
    for inbox in _open:
        inbox._changed.set()
