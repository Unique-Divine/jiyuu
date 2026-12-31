"""Each MCP session follows incoming messages by itself."""

import asyncio
from contextlib import asynccontextmanager
import json
from types import SimpleNamespace

from mcp.shared.memory import create_connected_server_and_client_session
from mcp.types import TextContent
import pytest
from telethon.tl.types import User

from telegram_mcp import inbox, runtime
from telegram_mcp.tools import events

ALICE = User(id=5, first_name="Alice", username="alice")
TIMEOUT = {"event": False, "reason": "timeout"}


async def arrive(message_id, *, account="work", chat_id=5, sender=ALICE):
    async def get_sender():
        return sender

    await events._on_new_incoming(
        account,
        SimpleNamespace(
            is_private=True,
            chat_id=chat_id,
            message=SimpleNamespace(id=message_id),
            get_sender=get_sender,
        ),
    )


@asynccontextmanager
async def session():
    async with create_connected_server_and_client_session(runtime.mcp._mcp_server) as client:

        async def wait(tool, **arguments):
            result = await client.call_tool(f"wait_for_{tool}_message", arguments)
            content = result.content[0]
            assert isinstance(content, TextContent)
            return json.loads(content.text)

        yield wait


@pytest.fixture(autouse=True)
def one_account(monkeypatch):
    monkeypatch.setattr(runtime, "clients", {"work": object()})


@pytest.mark.asyncio
async def test_sessions_do_not_take_each_others_messages():
    async with session() as first, session() as second:
        await arrive(1)
        await arrive(2)
        expected = {
            "event": True,
            "chat_id": 5,
            "name": "Alice",
            "username": "alice",
            "message_count": 2,
            "first_message_id": 1,
            "last_message_id": 2,
            "burst_seconds": 0.0,
        }
        assert await first("settled", settle_ms=0) == expected
        assert await first("settled", settle_ms=0, max_wait_ms=50) == TIMEOUT
        assert await second("settled", settle_ms=0) == expected
    assert not inbox._open


@pytest.mark.asyncio
async def test_new_message_is_reported_once_and_stays_pending():
    async with session() as wait:
        await arrive(1)
        chat = {"chat_id": 5, "name": "Alice", "username": "alice"}
        assert await wait("new", timeout=1) == {
            "event": True,
            "pending_chats": [{**chat, "count": 1, "last_message_id": 1}],
        }
        assert await wait("new", timeout=0.05) == TIMEOUT
        waiting = asyncio.create_task(wait("new", timeout=5))
        await asyncio.sleep(0.05)
        await arrive(2)
        assert (await waiting)["pending_chats"] == [{**chat, "count": 2, "last_message_id": 2}]
        assert (await wait("settled", settle_ms=0))["message_count"] == 2


@pytest.mark.asyncio
async def test_burst_settles_after_its_last_message():
    async with session() as wait:
        await arrive(1)
        waiting = asyncio.create_task(wait("settled", settle_ms=300, max_wait_ms=5000))
        await asyncio.sleep(0.2)
        await arrive(2)
        await asyncio.sleep(0.2)
        assert not waiting.done()
        assert (await waiting)["message_count"] == 2


@pytest.mark.asyncio
async def test_waits_report_only_the_selected_account(monkeypatch):
    monkeypatch.setattr(runtime, "clients", {"work": object(), "home": object()})
    async with session() as wait:
        await arrive(9, account="home")
        assert await wait("new", timeout=0.05) == TIMEOUT
        assert await wait("settled", settle_ms=0, max_wait_ms=50) == TIMEOUT
        await arrive(1, account="work")
        for selected, label, message in (({}, "work", 1), ({"account": "home"}, "home", 9)):
            (chat,) = (await wait("new", timeout=1, **selected))["pending_chats"]
            assert (chat["account"], chat["last_message_id"]) == (label, message)
            event = await wait("settled", settle_ms=0, **selected)
            assert (event["account"], event["last_message_id"]) == (label, message)


@pytest.mark.asyncio
async def test_bots_and_groups_are_ignored():
    async with session() as wait:
        await arrive(1, sender=User(id=6, bot=True))
        await arrive(2, sender=User(id=7, is_self=True))
        assert await wait("new", timeout=0.05) == TIMEOUT


@pytest.mark.asyncio
async def test_display_names_are_sanitized():
    async with session() as wait:
        await arrive(1, sender=User(id=5, first_name="Al\u202eice\n\x07ignore"))
        (chat,) = (await wait("new", timeout=1))["pending_chats"]
        assert chat["name"] == "Alice ignore"
