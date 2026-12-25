"""mark_as_read clears both the unread messages and the manual "Mark as unread" flag."""

from types import SimpleNamespace

import pytest
from telethon import functions, types

from telegram_mcp.tools import messages


class Client:
    def __init__(self):
        self.acknowledged = []
        self.requests = []

    async def send_read_acknowledge(self, entity):
        self.acknowledged.append(entity)

    async def get_input_entity(self, entity):
        return types.InputPeerChat(chat_id=entity.id)

    async def __call__(self, request):
        self.requests.append(request)
        return True


def configured_client(monkeypatch):
    client = Client()
    entity = SimpleNamespace(id=4242)

    async def resolve(chat_id, cl):
        return entity

    monkeypatch.setattr(messages, "get_client", lambda account=None: client)
    monkeypatch.setattr(messages, "resolve_entity", resolve)
    return client, entity


@pytest.mark.asyncio
async def test_mark_as_read_also_clears_manual_unread_mark(monkeypatch):
    client, entity = configured_client(monkeypatch)

    result = await messages.mark_as_read(-4242)

    assert result == "Marked all messages as read in chat -4242."
    assert client.acknowledged == [entity]
    [request] = client.requests
    assert isinstance(request, functions.messages.MarkDialogUnreadRequest)
    assert request.unread is False
    assert request.peer == types.InputDialogPeer(peer=types.InputPeerChat(chat_id=4242))
