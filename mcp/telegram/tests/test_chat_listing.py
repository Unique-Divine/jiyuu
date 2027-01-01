"""Chat discovery exposes dialog checkpoints without per-chat history reads."""

import asyncio
import json
from datetime import datetime, timezone
from types import SimpleNamespace

import pytest
from telethon import errors

from telegram_mcp.tools import chats


def configured_client(monkeypatch, dialogs):
    class Client:
        def __init__(self):
            self.calls = []

        async def get_dialogs(self, **kwargs):
            self.calls.append(kwargs)
            limit = kwargs.get("limit")
            return dialogs if limit is None else dialogs[:limit]

        async def iter_dialogs(self, **kwargs):
            self.calls.append(kwargs)
            for row in dialogs:
                yield row

        async def __call__(self, request):
            raise AssertionError("Listing metadata must not fetch per-chat details")

    async def connected(client):
        pass

    client = Client()
    monkeypatch.setattr(chats, "get_client", lambda account=None: client)
    monkeypatch.setattr(chats, "ensure_connected", connected)
    monkeypatch.setattr(chats, "get_marked_id", lambda entity: -entity.id)
    monkeypatch.setattr(chats, "get_entity_filter_type", lambda entity: "group")
    monkeypatch.setattr(chats, "get_entity_type", lambda entity: "group")
    return client


def dialog(number, message=None, unread=0):
    return SimpleNamespace(
        entity=SimpleNamespace(id=number, title=f"Sai {number}"),
        message=message,
        unread_count=unread,
        archived=False,
    )


def decode(output):
    value, _ = json.JSONDecoder().raw_decode(output)
    return value["results"]


@pytest.mark.asyncio
async def test_list_chats_reuses_latest_message_metadata_even_when_account_read(monkeypatch):
    date = datetime(2026, 11, 4, 6, 30, tzinfo=timezone.utc)
    client = configured_client(
        monkeypatch,
        [dialog(1, SimpleNamespace(id=312, date=date)), dialog(2)],
    )
    rows = decode(await chats.list_chats(chat_type="group", limit=10))

    assert client.calls == [{"limit": 10, "archived": None}]
    assert rows[0]["chat_id"] == -1
    assert rows[0]["last_message_id"] == 312
    assert rows[0]["last_message_date"] == date.isoformat()
    assert rows[0]["unread"] == 0
    assert rows[1]["last_message_id"] is None
    assert rows[1]["last_message_date"] is None
    assert "last_message" not in rows[0]


@pytest.mark.asyncio
async def test_get_chats_metadata_preserves_pagination_and_handles_missing_dialog_message(
    monkeypatch,
):
    date = datetime(2026, 11, 4, 7, tzinfo=timezone.utc)
    missing = SimpleNamespace(entity=SimpleNamespace(id=3, title="Sai 3"))
    client = configured_client(
        monkeypatch,
        [dialog(1), dialog(2, SimpleNamespace(id=99, date=date)), missing],
    )
    page_two = decode(await chats.get_chats(page=2, page_size=1))
    page_three = decode(await chats.get_chats(page=3, page_size=1))

    assert client.calls == [{"limit": 2}, {"limit": 3}]
    assert [row["chat_id"] for row in page_two] == [-2]
    assert page_two[0]["last_message_id"] == 99
    assert page_two[0]["last_message_date"] == date.isoformat()
    assert page_three[0]["last_message_id"] is None
    assert page_three[0]["last_message_date"] is None


@pytest.mark.asyncio
async def test_get_chats_reports_page_beyond_available_dialogs(monkeypatch):
    client = configured_client(monkeypatch, [dialog(1)])

    assert await chats.get_chats(page=2, page_size=1) == "Page out of range."
    assert client.calls == [{"limit": 2}]


@pytest.mark.asyncio
async def test_get_chats_bounds_a_stalled_dialog_read(monkeypatch):
    cancelled = asyncio.Event()

    class Client:
        async def get_dialogs(self, **kwargs):
            try:
                await asyncio.Event().wait()
            finally:
                cancelled.set()

    configured_client(monkeypatch, [])
    monkeypatch.setattr(chats, "get_client", lambda account=None: Client())
    monkeypatch.setattr(chats, "GET_CHATS_TIMEOUT", 0.01)

    result = json.loads(await chats.get_chats(page_size=5))["error"]

    assert cancelled.is_set()
    assert result["type"] == "timeout"
    assert result["request"] == "get_dialogs"
    assert "smaller page or page_size" in result["message"]


@pytest.mark.asyncio
async def test_get_chats_flood_wait_is_explicit_and_later_calls_skip_telegram(monkeypatch):
    connects = []

    class Client:
        def __init__(self):
            self.calls = 0

        async def get_dialogs(self, **kwargs):
            self.calls += 1
            raise errors.FloodWaitError(request=None, capture=420)

    async def connected(client):
        connects.append(client)

    client = Client()
    configured_client(monkeypatch, [])
    monkeypatch.setattr(chats, "get_client", lambda account=None: client)
    monkeypatch.setattr(chats, "ensure_connected", connected)

    first = json.loads(await chats.get_chats(page=2, page_size=5))["error"]
    second = json.loads(await chats.get_chats(page=1, page_size=5))["error"]

    assert first["type"] == "flood_wait"
    assert first["wait_seconds"] == 420
    assert first["source"] == "telegram"
    assert second["type"] == "flood_wait"
    assert second["source"] == "cooldown"
    assert second["retry_at"] == first["retry_at"]
    # The cooldown refuses before reconnect checks or another dialog read.
    assert client.calls == 1
    assert connects == [client]


@pytest.mark.asyncio
async def test_unread_filter_remains_account_state_and_does_not_change_metadata(monkeypatch):
    client = configured_client(
        monkeypatch,
        [dialog(1, SimpleNamespace(id=100)), dialog(2, SimpleNamespace(id=200), unread=2)],
    )
    rows = decode(await chats.list_chats(unread_only=True))

    assert len(client.calls) == 1
    assert len(rows) == 1
    assert rows[0]["chat_id"] == -2
    assert rows[0]["unread"] == 2
    assert rows[0]["last_message_id"] == 200
    assert rows[0]["last_message_date"] is None


@pytest.mark.asyncio
@pytest.mark.parametrize("predecessor,max_id", [(123456, 27), (None, None)])
async def test_full_chat_reuses_migration_metadata_without_extra_api_requests(
    monkeypatch, predecessor, max_id
):
    entity = SimpleNamespace(id=100, title="Sai migrated chat")
    requests = []

    class Client:
        async def __call__(self, request):
            requests.append(request)
            return SimpleNamespace(
                chats=[entity],
                full_chat=SimpleNamespace(
                    about="",
                    migrated_from_chat_id=predecessor,
                    migrated_from_max_id=max_id,
                ),
            )

    async def connected(client):
        pass

    async def resolve(chat_id, client):
        return entity

    monkeypatch.setattr(chats, "get_client", lambda account=None: Client())
    monkeypatch.setattr(chats, "ensure_connected", connected)
    monkeypatch.setattr(chats, "resolve_entity", resolve)
    monkeypatch.setattr(chats, "get_marked_id", lambda entity: -1000000000000 - entity.id)

    result = json.loads(await chats.get_full_chat(chat_id=-1000000000100))

    assert len(requests) == 1
    assert isinstance(requests[0], chats.functions.channels.GetFullChannelRequest)
    assert result["migrated_from_chat_id"] == predecessor
    assert result["migrated_from_chat_marked_id"] == (-predecessor if predecessor else None)
    assert result["migrated_from_max_id"] == max_id


@pytest.mark.asyncio
async def test_dialog_cursor_uses_raw_page_even_when_every_row_is_filtered(monkeypatch):
    date = datetime(2026, 11, 4, 7, tzinfo=timezone.utc)
    dialogs = [dialog(i, SimpleNamespace(id=17, date=date)) for i in (1, 2, 3, 4)]
    client = configured_client(monkeypatch, dialogs)
    monkeypatch.setattr(
        chats, "get_entity_filter_type", lambda e: "group" if e.id <= 2 else "user"
    )

    assert (
        await chats.list_chats(chat_type="user", limit=2)
        == "No chats found matching the criteria."
    )
    first = json.loads(await chats.list_chats(chat_type="user", limit=2, cursor="start"))
    assert first["results"] == []
    assert first["next_cursor"]
    last = json.loads(
        await chats.list_chats(chat_type="user", limit=2, cursor=first["next_cursor"])
    )
    assert client.calls == [{"limit": 2, "archived": None}, {"archived": None}]
    assert [row["chat_id"] for row in last["results"]] == [-3, -4]
    assert last["next_cursor"] is None
    assert "next_cursor" not in json.loads(await chats.list_chats())


@pytest.mark.asyncio
async def test_pinned_and_undated_prefix_does_not_skip_newer_dialogs(monkeypatch):
    date = datetime(2026, 11, 4, 7, tzinfo=timezone.utc)
    pinned = dialog(1, SimpleNamespace(id=1, date=date))
    pinned.pinned = True
    configured_client(
        monkeypatch, [pinned, dialog(2), dialog(3, SimpleNamespace(id=2, date=date))]
    )
    cursor = "start"
    for number in (1, 2, 3):
        result = json.loads(await chats.list_chats(limit=1, cursor=cursor))
        assert result["results"][0]["chat_id"] == -number
        cursor = result["next_cursor"]
    assert cursor is None


@pytest.mark.asyncio
async def test_history_offset_is_exclusive_and_default_request_is_unchanged(monkeypatch):
    from telethon.tl import types
    from telegram_mcp.tools import messages

    calls = []

    class Client:
        async def get_messages(self, entity, **kwargs):
            calls.append(kwargs)
            return [
                types.Message(
                    i, types.PeerUser(7), datetime(2026, 1, 1, tzinfo=timezone.utc), "test"
                )
                for i in (23, 18, 6)
                if i < kwargs.get("offset_id", 99)
            ][: kwargs["limit"]]

    async def resolve(chat_id, client):
        return chat_id

    monkeypatch.setattr(messages, "get_client", lambda account: Client())
    monkeypatch.setattr(messages, "resolve_entity", resolve)
    first = decode(await messages.get_history(7, limit=2))
    second = decode(await messages.get_history(7, limit=2, before_id=first[-1]["id"]))
    assert calls == [{"limit": 2}, {"limit": 2, "offset_id": 18}]
    assert [m["id"] for m in first + second] == [23, 18, 6]


@pytest.mark.asyncio
async def test_paged_dialogs_preserve_flood_wait(monkeypatch):
    client = configured_client(monkeypatch, [])

    async def limited(**kwargs):
        yield dialog(1)
        raise errors.FloodWaitError(request=None, capture=420)

    monkeypatch.setattr(client, "iter_dialogs", limited)
    result = json.loads(await chats.list_chats(cursor="start"))
    assert result["error"]["wait_seconds"] == 420
    assert "next_cursor" not in result
