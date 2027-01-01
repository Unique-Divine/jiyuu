"""Exercise Telethon's actual dialog iterator and resolver without a network."""

import json
from datetime import datetime, timezone
from itertools import product
from random import Random

import pytest
from telethon import TelegramClient, functions, types, utils
from telethon.sessions import StringSession

from telegram_mcp.tools import chats


class DialogClient(TelegramClient):
    """Only the transport is replaced. Dialogs are in Telegram's pinned-first order."""

    def __init__(self, rows):
        super().__init__(StringSession(), 123, "invented")
        self.rows = rows
        self.requests = []

    async def __call__(self, request, *args, **kwargs):
        assert isinstance(request, functions.messages.GetDialogsRequest)
        await request.resolve(self, utils)
        start = getattr(request.offset_peer, "user_id", 0)
        self.requests.append(start)
        if request.offset_id:
            assert request.offset_id == start
            pinned, dated = self.rows[start - 1]
            assert dated
            assert request.offset_date.timestamp() == 100000 - (500 if pinned else 0) - start // 3
        dialogs, messages, users = [], [], []
        for i, (pinned, dated) in enumerate(self.rows[start:], start + 1):
            if request.exclude_pinned and pinned:
                continue
            user = types.User(id=i, first_name=f"Peer {i}", access_hash=1000 + i)
            peer = types.PeerUser(i)
            users.append(user)
            dialogs.append(
                types.Dialog(peer, i, 0, 0, 0, 0, 0, 0, types.PeerNotifySettings(), pinned=pinned)
            )
            if dated:
                stamp = 100000 - (500 if pinned else 0) - i // 3
                messages.append(
                    types.Message(i, peer, datetime.fromtimestamp(stamp, timezone.utc), "invented")
                )
            if len(dialogs) == request.limit:
                break
        return types.messages.DialogsSlice(len(self.rows), dialogs, messages, [], users)


@pytest.fixture
def install(monkeypatch):
    async def connected(client):
        pass

    def configure(rows):
        client = DialogClient(rows)
        monkeypatch.setattr(chats, "get_client", lambda account: client)
        return client

    monkeypatch.setattr(chats, "ensure_connected", connected)
    return configure


async def collect(size):
    found = []
    cursor = "start"
    while cursor is not None:
        page = json.loads(await chats.list_chats(limit=size, cursor=cursor))
        assert len(page["results"]) <= size
        found.extend(row["chat_id"] for row in page["results"])
        cursor = page["next_cursor"]
        assert cursor is None or page["results"]
        assert len(found) <= 500
    return found


@pytest.mark.asyncio
async def test_undated_boundary_does_not_skip_chat_three(install):
    install([(False, i != 2) for i in range(1, 5)])
    assert await collect(2) == [1, 2, 3, 4]


@pytest.mark.asyncio
async def test_every_dialog_across_pinned_and_undated_boundaries(install):
    rng = Random(2268)
    for size in (1, 2, 3, 5, 9, 17, 49, 50, 99, 100):
        count = 3 * size + 3
        for boundary, delta, missing in product(
            (size, 2 * size, 3 * size), (-1, 0, 1), (-1, 0, 1)
        ):
            # Vary the end of the pinned prefix and the missing message independently.
            rows = [(i <= boundary + delta, i != boundary + missing) for i in range(1, count + 1)]
            install(rows)
            assert await collect(size) == list(range(1, count + 1)), (
                size,
                boundary,
                delta,
                missing,
            )
        for _ in range(12):
            count = rng.randrange(280)
            pinned = rng.randrange(min(count, 10) + 1)
            rows = [(i < pinned, rng.random() > 0.3) for i in range(count)]
            install(rows)
            assert await collect(size) == list(range(1, count + 1)), (size, rows)


@pytest.mark.asyncio
async def test_restart_returns_explicit_expiry_and_allows_fresh_scan(install):
    rows = [(False, True)] * 104
    install(rows)
    first = json.loads(await chats.list_chats(limit=2, cursor="start"))
    fresh = install(rows)
    result = json.loads(await chats.list_chats(limit=2, cursor=first["next_cursor"]))
    assert result["error"]["type"] == "cursor_expired"
    assert not fresh.requests
    assert await collect(50) == list(range(1, 105))
    assert len(fresh.requests) == 2


@pytest.mark.asyncio
async def test_wait_mid_page_keeps_buffered_rows_and_retry_token(install, monkeypatch):
    client = install([(False, True)] * 120)
    send = DialogClient.__call__
    from telethon import errors

    async def limited(self, request):
        if len(self.requests) == 1:
            monkeypatch.setattr(DialogClient, "__call__", send)
            raise errors.FloodWaitError(request=None, capture=420)
        return await send(self, request)

    monkeypatch.setattr(DialogClient, "__call__", limited)
    first = json.loads(await chats.list_chats(limit=60, cursor="start"))
    cursor = first["next_cursor"]
    wait = json.loads(await chats.list_chats(limit=60, cursor=cursor))
    assert wait["error"]["wait_seconds"] == 420
    last = json.loads(await chats.list_chats(limit=60, cursor=cursor))
    assert [row["chat_id"] for row in last["results"]] == list(range(61, 121))
    assert last["next_cursor"] is None
    assert client.requests == [0, 100]
