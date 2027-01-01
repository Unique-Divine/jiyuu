from mcp.server.fastmcp import FastMCP
import pytest

from telegram_mcp import runner


def test_shared_mcp_keeps_non_quota_tools_and_gates_member_adds():
    app = FastMCP("fixture")

    def tool() -> None:
        pass

    for name in (
        "send_message",
        "promote_admin",
        "wait_for_new_message",
        "export_chat_invite",
        "create_group",
        "create_channel",
        "invite_to_group",
        "join_chat_by_link",
        "import_chat_invite",
    ):
        app.add_tool(tool, name=name)
    runner._configure_broker_tools(app)
    assert {tool.name for tool in app._tool_manager.list_tools()} == {
        "send_message",
        "promote_admin",
        "wait_for_new_message",
        "export_chat_invite",
        "invite_to_group",
    }


@pytest.mark.asyncio
async def test_existing_admin_changes_cannot_add_nonmembers(monkeypatch):
    from types import SimpleNamespace
    from telethon import types
    from telegram_mcp.tools.groups import _broker_admin_target_is_member

    calls = []
    peer = types.InputPeerUser(22, 0)
    channel = types.InputChannel(99, 0)

    async def permissions(request):
        calls.append(request)
        return SimpleNamespace(participant=types.ChannelParticipantLeft(peer=types.PeerUser(22)))

    assert await _broker_admin_target_is_member(permissions, channel, peer)
    assert calls == []
    monkeypatch.setenv("TELEGRAM_BROKER", "1")
    assert not await _broker_admin_target_is_member(permissions, channel, peer)
    assert len(calls) == 1


@pytest.mark.asyncio
async def test_shared_server_refuses_create_and_join_through_both_catalogs():
    from telegram_mcp.runtime import TelegramMCP
    from mcp.types import TextContent

    server = TelegramMCP("fixture")
    runner._configure_broker_tools(server)
    for action, kwargs in [
        ("create_group", dict(title="Example", user_ids=[7])),
        ("create_channel", dict(title="Example")),
        ("join", dict(chat_id=7)),
        ("join_by_invite", dict(invite="+Example")),
    ]:
        result = await server.call_tool("chat_manage", dict(action=action, **kwargs))
        assert isinstance(result, list) and isinstance(result[0], TextContent)
        assert "shared mode" in result[0].text
