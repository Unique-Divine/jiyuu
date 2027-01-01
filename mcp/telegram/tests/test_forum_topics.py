import json
from types import SimpleNamespace

import pytest
from telethon.tl import functions
from telethon.tl.types import Channel

from telegram_mcp.tools import chats


def _supergroup(*, forum=False):
    return Channel(
        id=12345,
        title="Hermes Topics",
        photo=chats.types.ChatPhotoEmpty(),
        date=None,
        creator=True,
        left=False,
        broadcast=False,
        verified=False,
        megagroup=True,
        restricted=False,
        signatures=False,
        min=False,
        scam=False,
        has_link=False,
        has_geo=False,
        slowmode_enabled=False,
        call_active=False,
        call_not_empty=False,
        fake=False,
        gigagroup=False,
        noforwards=False,
        join_to_send=False,
        join_request=False,
        forum=forum,
        stories_hidden=False,
        stories_hidden_min=False,
        stories_unavailable=False,
        access_hash=67890,
    )


class RecordingClient:
    def __init__(self, result=None):
        self.requests = []
        self.result = result or SimpleNamespace(updates=[])

    async def __call__(self, request):
        self.requests.append(request)
        return self.result


@pytest.mark.asyncio
@pytest.mark.parametrize("tabs", [True, False])
async def test_enable_forum_topics_sends_toggle_forum_request(monkeypatch, tabs):
    entity = _supergroup(forum=False)
    client = RecordingClient()

    async def fake_resolve(chat_id, cl):
        return entity

    monkeypatch.setattr(chats, "get_client", lambda account=None: client)
    monkeypatch.setattr(chats, "resolve_entity", fake_resolve)

    result = await chats.enable_forum_topics(chat_id=12345, tabs=tabs)

    assert result == "Forum topics enabled for Hermes Topics."
    assert len(client.requests) == 1
    request = client.requests[0]
    assert isinstance(request, functions.channels.ToggleForumRequest)
    assert request.channel is entity
    assert request.enabled is True
    assert request.tabs is tabs
    assert request.sidebar is False
    assert entity.forum is True


@pytest.mark.asyncio
async def test_create_forum_topic_sends_raw_create_forum_topic_request(monkeypatch):
    entity = _supergroup(forum=True)
    client = RecordingClient(SimpleNamespace(updates=[SimpleNamespace(id=777)]))

    async def fake_resolve(chat_id, cl):
        return entity

    monkeypatch.setattr(chats, "get_client", lambda account=None: client)
    monkeypatch.setattr(chats, "resolve_entity", fake_resolve)

    result = await chats.create_forum_topic(chat_id=12345, title="Dev", icon_color=0x6FB9F0)

    payload = json.loads(result)
    assert payload["results"] == [{"chat_id": -1000000012345, "topic_id": 777, "title": "Dev"}]
    assert len(client.requests) == 1
    request = client.requests[0]
    assert isinstance(request, chats.CreateForumTopicRequest)
    assert request.peer is entity
    assert request.title == "Dev"
    assert request.icon_color == 0x6FB9F0
    assert isinstance(request.random_id, int)


@pytest.mark.asyncio
async def test_create_forum_topic_requires_forum_enabled(monkeypatch):
    entity = _supergroup(forum=False)
    client = RecordingClient()

    async def fake_resolve(chat_id, cl):
        return entity

    monkeypatch.setattr(chats, "get_client", lambda account=None: client)
    monkeypatch.setattr(chats, "resolve_entity", fake_resolve)

    result = await chats.create_forum_topic(chat_id=12345, title="Dev")

    assert (
        result
        == "The specified supergroup does not have forum topics enabled. Use chat_manage action=enable_topics first."
    )
    assert client.requests == []


@pytest.mark.asyncio
@pytest.mark.parametrize("creation", [False, True])
async def test_short_page_uses_ordering_date_and_detects_stalls(monkeypatch, creation):
    from datetime import datetime, timezone
    from telegram_mcp.routes import dispatch

    created = datetime.fromtimestamp(1700000000, timezone.utc)
    active = datetime.fromtimestamp(1800000000, timezone.utc)
    topic = SimpleNamespace(id=37, top_message=77, date=created)
    result = SimpleNamespace(
        topics=[topic],
        messages=[SimpleNamespace(id=77, date=active)],
        count=3,
        order_by_create_date=creation,
    )
    client = RecordingClient(result)

    async def resolve(chat_id, cl):
        return _supergroup(forum=True)

    monkeypatch.setattr(chats, "get_client", lambda account: client)
    monkeypatch.setattr(chats, "resolve_entity", resolve)
    args = dict(view="topics", chat_id=1, query="example")
    first = json.loads(await dispatch("chat_read", args))
    assert first["results"][0]["last_activity"] == active.isoformat()
    second = json.loads(await dispatch("chat_read", dict(args, cursor=first["next_cursor"])))
    req = client.requests[1]
    assert (req.offset_topic, req.offset_id, req.offset_date, req.q) == (
        37,
        77,
        1700000000 if creation else 1800000000,
        "example",
    )
    assert second["next_cursor"] is None and "Repeated" in second["paging_error"]
    result.messages = []
    topic.date = None
    incomplete = json.loads(await dispatch("chat_read", args))
    assert incomplete["next_cursor"] is None and "Missing" in incomplete["paging_error"]
