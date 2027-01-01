"""Exercise the actual public dispatch path without connecting an account."""

import pytest

from telegram_mcp.routes import TOOLS, arguments, dispatch


def test_catalog_matches_routes():
    assert len(TOOLS) == 20
    for name, group in TOOLS.items():
        definition = group.definition(name)
        fields = set().union(*(route.fields for route in group.routes.values()))
        if group.selector:
            fields.add(group.selector)
        assert fields == set(definition.inputSchema["properties"]), name
        assert definition.inputSchema["additionalProperties"] is False


@pytest.mark.asyncio
async def test_every_action_rejects_every_irrelevant_field_before_dispatch(monkeypatch):
    fields = set().union(*(g.schema["properties"] for g in TOOLS.values())) | {"unknown"}
    for name, group in TOOLS.items():
        for action, route in group.routes.items():

            async def unexpected(**kwargs):
                pytest.fail(f"Dispatched {name} {action}")

            # Force the actual dispatcher to fail the test if it calls any handler.
            from dataclasses import replace
            from functools import wraps

            monkeypatch.setitem(
                group.routes, action, replace(route, handler=wraps(route.handler)(unexpected))
            )
            args = {group.selector: action} if group.selector else {}
            for key in fields - route.fields - {group.selector}:
                result = await dispatch(name, {**args, key: False})
                assert "Does not take" in result and key in result, (name, action, key, result)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "name,args",
    [
        ("history_clear", dict(chat_id=1, all=False)),
        ("history_clear", dict(chat_id=1, all=True, up_to_message_id=2)),
        ("history_clear", dict(chat_id=1, up_to_message_id=0)),
        ("message_delete", dict(action="messages", chat_id=1, message_ids=[2])),
        ("message_change", dict(action="pin", chat_id=1, message_id=-1)),
        (
            "message_send",
            dict(
                action="forward", chat_id=1, from_chat_id=2, message_ids=[1, 2], expand_album=True
            ),
        ),
        ("message_send", dict(action="text", chat_id=1, text="hi", reply_to=0)),
        ("message_read", dict(chat_id=1, order="oldest")),
        ("chat_list", dict(page=2, cursor="start")),
        ("chat_organize", dict(action="save_draft", chat_id=1, text="")),
        ("account_edit", dict(action="set_profile")),
        ("account_edit", dict(action="set_privacy", privacy_key="phone", allow_users=[])),
        ("account_edit", dict(action="set_privacy", privacy_key="phone", everyone=False)),
        ("account_edit", dict(action="add_contact", phone="1", username="example")),
        ("account_read", dict(view="accounts", account="other")),
        ("member_manage", dict(action="set_admin", chat_id=1, user_id=2, rights=[])),
        ("message_wait", {}),
    ],
)
async def test_no_change_on_invalid_input(name, args):
    assert "Nothing was changed" in await dispatch(name, args)


def test_replacements_and_presence():
    def mapped(name, action, **args):
        group = TOOLS[name]
        return arguments(group, group.routes[action], args, None)

    assert mapped("history_clear", "", all=True, for_everyone=False) == {
        "max_id": 0,
        "revoke": False,
    }
    assert mapped("button_press", "", button="0") == {"button_text": "0"}
    assert mapped("button_press", "", button=0) == {"button_index": 0}
    assert mapped("message_wait", "settled", timeout=1.25, settle_ms=0)["max_wait_ms"] == 1250
    assert mapped("chat_organize", "create_folder", exclude=[])["exclude_archived"] is False
    rights = mapped("member_manage", "set_admin", rights=["pin_messages"])
    assert len(rights) == 12 and rights["pin_messages"] and sum(rights.values()) == 1
    permissions = mapped("chat_manage", "set_permissions", members_may=[])
    assert len(permissions) == 11 and not any(permissions.values())


@pytest.mark.asyncio
async def test_combined_send_and_partial_forward(monkeypatch):
    from telegram_mcp.tools import messages
    from telethon import types
    import json

    calls = []

    class Client:
        async def send_message(self, peer, text, **options):
            calls.append(options)

        async def forward_messages(self, to, ids, source):
            calls.append(ids)
            return [object(), None]

    client = Client()

    async def resolve(identifier, client):
        return types.User(id=identifier)

    monkeypatch.setattr(messages, "get_client", lambda account: client)
    monkeypatch.setattr(messages, "resolve_entity", resolve)
    await dispatch(
        "message_send",
        dict(action="text", chat_id=11, text="Hi", send_at=2100000000, reply_to=42, format="html"),
    )
    assert calls[0]["reply_to"] == 42 and calls[0]["parse_mode"] == "html"
    assert calls[0]["schedule"].timestamp() == 2100000000
    result = await dispatch(
        "message_send", dict(action="forward", chat_id=22, from_chat_id=11, message_ids=[4, 9])
    )
    assert calls[1] == [4, 9] and json.loads(result)["unconfirmed"] == [9]


@pytest.mark.asyncio
async def test_delete_preflights_whole_peer_and_honors_scope(monkeypatch):
    from telegram_mcp.tools import messages
    from telethon import types

    requests = []

    class Client:
        async def get_messages(self, entity, ids):
            return [
                types.Message(id=i, date=None, peer_id=types.PeerUser(i), message="test")
                for i in ids
            ]

        async def __call__(self, request):
            requests.append(request)

    async def resolve(identifier, client):
        return types.User(id=identifier)

    async def connected(client):
        pass

    monkeypatch.setattr(messages, "get_client", lambda account: Client())
    monkeypatch.setattr(messages, "ensure_connected", connected)
    monkeypatch.setattr(messages, "resolve_entity", resolve)
    args = dict(action="messages", chat_id=7, for_everyone=False)
    assert "[8]" in await dispatch("message_delete", dict(args, message_ids=[7, 8]))
    assert not requests
    await dispatch("message_delete", dict(args, message_ids=[7]))
    assert len(requests) == 1 and requests[0].revoke is False


@pytest.mark.asyncio
async def test_history_dates_page_and_direction(monkeypatch):
    import json
    from datetime import datetime, timezone
    from telegram_mcp.tools import messages
    from telethon import types

    class Client:
        async def iter_messages(self, entity, reverse, offset_id=0, **kwargs):
            for i in sorted((2, 5, 8, 11, 14), reverse=not reverse):
                if offset_id and (i <= offset_id if reverse else i >= offset_id):
                    continue
                yield types.Message(
                    id=i,
                    date=datetime(2026, 1, i, tzinfo=timezone.utc),
                    peer_id=types.PeerUser(7),
                    message="test",
                )

    async def resolve(identifier, client):
        return types.User(id=identifier, first_name="Example")

    monkeypatch.setattr(messages, "get_client", lambda account: Client())
    monkeypatch.setattr(messages, "resolve_entity", resolve)
    for order, expected in [("oldest", [5, 8, 11]), ("newest", [11, 8, 5])]:
        args = dict(chat_id=7, since="2026-01-05", until="2026-01-11", order=order, limit=2)
        first = json.loads(await dispatch("message_read", args))
        second = json.loads(
            await dispatch("message_read", dict(args, cursor=first["next_cursor"]))
        )
        assert [r["id"] for r in first["results"] + second["results"]] == expected
        assert second["next_cursor"] is None and second["contact_name"] == "Example"
        assert json.loads(await dispatch("message_read", dict(args, page=2))) == second
