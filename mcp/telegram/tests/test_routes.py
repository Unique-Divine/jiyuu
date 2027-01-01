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


def example(schema):
    if "enum" in schema:
        return schema["enum"][0]
    kind = schema["type"]
    if isinstance(kind, list):
        kind = kind[0]
    if kind == "array":
        return [example(schema["items"]) for _ in range(schema.get("minItems", 1))]
    if kind == "object":
        return {key: example(prop) for key, prop in schema["properties"].items()}
    return {"integer": 1, "string": "example", "boolean": True, "number": 1.25}[kind]


@pytest.mark.asyncio
async def test_every_action_rejects_every_irrelevant_field_before_dispatch(monkeypatch):
    from dataclasses import replace
    from functools import wraps
    import inspect

    fields = {k: v for g in TOOLS.values() for k, v in g.schema["properties"].items()}
    for name, group in TOOLS.items():
        props = group.schema["properties"]
        for action, route in group.routes.items():
            calls = []

            @wraps(route.handler)
            async def record(**kwargs):
                inspect.signature(route.handler).bind(**kwargs)
                calls.append(kwargs)
                return "called"

            monkeypatch.setitem(group.routes, action, replace(route, handler=record))
            args = {group.selector: action} if group.selector else {}
            keys = route.required.split()
            if route.one_of:
                keys.append(route.one_of.split()[0])
            if route.at_least_one:
                keys.append(route.optional.split()[0])
            args.update({key: example(props[key]) for key in keys})
            assert await dispatch(name, args) == "called", (name, action)
            for key in fields.keys() - route.fields - {group.selector}:
                value = example(props.get(key, fields[key]))
                result = await dispatch(name, {**args, key: value})
                assert "Does not take" in result and key in result, (name, action, key, result)
            for value in (False, 0, None):
                assert "unknown" in await dispatch(name, {**args, "unknown": value})
            assert len(calls) == 1


@pytest.mark.asyncio
async def test_errors_collect_independent_problems_without_values():
    bad_key = "https://t.me/+ExampleOnly"
    result = await dispatch(
        "member_add",
        {
            "action": "add",
            "history_messages": 101,
            "user_idz": 3,
            bad_key: True,
            "a" * 41: "private",
        },
    )
    assert all(
        k in result for k in ("user_idz", "2 unnamed", "Missing chat_id, user_ids", "0 and 100")
    )
    assert "ExampleOnly" not in result and "private" not in result
    result = await dispatch(
        "chat_manage", dict(action="set_permissions", expires_at="wrong", typo=0)
    )
    assert "typo" in result and "Invalid expires_at" in result and "Missing" in result


@pytest.mark.asyncio
async def test_time_bounds_and_integer_inputs(monkeypatch):
    from dataclasses import replace

    calls = []

    async def record(**kwargs):
        calls.append(kwargs)
        return "called"

    for name, action in [
        ("chat_manage", "set_permissions"),
        ("button_press", ""),
        ("message_wait", "settled"),
        ("message_change", "pin"),
    ]:
        routes = TOOLS[name].routes
        monkeypatch.setitem(routes, action, replace(routes[action], handler=record))
    args = dict(action="set_permissions", chat_id=-42, members_may=[])
    for stamp in (0, 2147483647, "2030-01-01T01:00:00+01:00"):
        assert await dispatch("chat_manage", dict(args, expires_at=stamp)) == "called"
    assert [c["until_date"] for c in calls] == [0, 2147483647, 1893456000]
    for stamp in (2147483648, 4294967296, "2106-02-07T06:28:16Z", "1970-01-01T00:00:00Z"):
        assert "Invalid expires_at" in await dispatch("chat_manage", dict(args, expires_at=stamp))
    for button in (0.0, -1.0, 0, "0"):
        await dispatch("button_press", dict(chat_id=1, message_id=1, button=button))
    assert len(calls) == 5 and calls[-2]["button_index"] == 0 and calls[-1]["button_text"] == "0"
    await dispatch("message_wait", dict(mode="settled", timeout=1.25))
    assert calls[-1]["max_wait_ms"] == 1250
    assert "integers" in await dispatch(
        "message_delete", dict(action="scheduled", chat_id=1, message_ids=[2.0])
    )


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

        async def get_messages(self, entity, ids):
            def member(mid):
                return types.Message(
                    mid, types.PeerUser(11), date=None, message="sample", grouped_id=1
                )

            return [member(4), member(9)] if isinstance(ids, list) else member(4)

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
    partial = json.loads(
        await dispatch(
            "message_send",
            dict(
                action="forward", chat_id=22, from_chat_id=11, message_ids=[4], expand_album=True
            ),
        )
    )
    assert (
        partial["from_chat_id"],
        partial["to_chat_id"],
        partial["expanded_from"],
        partial["unconfirmed"],
    ) == (11, 22, 4, [9])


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
    assert "message 7" in await dispatch("message_delete", dict(args, message_ids=[7]))
    assert len(requests) == 1 and requests[0].revoke is False


@pytest.mark.asyncio
async def test_history_dates_page_and_direction(monkeypatch):
    import json
    from datetime import datetime, timezone
    from telegram_mcp.tools import messages
    from telethon import types

    class Client:
        async def iter_messages(self, entity, reverse, offset_id=0, **kwargs):
            if stamp := kwargs.get("offset_date"):
                assert -(2**31) <= stamp.timestamp() < 2**31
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
    for until in ("2038-01-19T03:14:07Z", "2100-01-01"):
        for order in ("newest", "oldest"):
            assert (
                len(
                    json.loads(
                        await dispatch(
                            "message_read",
                            dict(chat_id=7, since="1800-01-01", until=until, order=order),
                        )
                    )["results"]
                )
                == 5
            )
    assert json.loads(await messages.get_history(7, before_id=0)) == {
        "error": {
            "type": "tool_error",
            "message": "Telegram MCP could not finish this call.",
            "detail": "ValueError",
        }
    }
    for order, expected in [("oldest", [5, 8, 11]), ("newest", [11, 8, 5])]:
        args = dict(chat_id=7, since="2026-01-05", until="2026-01-11", order=order, limit=2)
        first = json.loads(await dispatch("message_read", args))
        second = json.loads(
            await dispatch("message_read", dict(args, cursor=first["next_cursor"]))
        )
        assert [r["id"] for r in first["results"] + second["results"]] == expected
        assert second["next_cursor"] is None and second["contact_name"] == "Example"
        assert json.loads(await dispatch("message_read", dict(args, page=2))) == second


@pytest.mark.asyncio
async def test_invalid_cursors_do_not_resolve_peers(monkeypatch):
    from telegram_mcp.tools import chats, messages

    def unexpected(account):
        pytest.fail("cursor reached account lookup")

    for module in (chats, messages):
        monkeypatch.setattr(module, "get_client", unexpected)
    for cursor in ("example", -1, 2**63):
        assert "cursor" in await dispatch(
            "user_read", dict(view="chats", user_id=7, cursor=cursor)
        )
    for cursor in (-1, 2**31, "1:2:2147483648"):
        assert "cursor" in await dispatch(
            "chat_read", dict(view="topics", chat_id=7, cursor=cursor)
        )
    for cursor in ("11", 0, 2**31):
        assert "cursor" in await dispatch("message_read", dict(chat_id=7, cursor=cursor))


@pytest.mark.asyncio
async def test_mixed_accounts_keep_recovery_instructions(monkeypatch):
    import json
    from telethon import types
    from telegram_mcp.tools import accounts

    async def profile(cl):
        if cl == "bad":
            raise accounts.login_required(cl)
        return types.User(1, first_name="Example", phone="123", status=types.UserStatusRecently())

    monkeypatch.setattr(accounts, "clients", {"good": "good", "bad": "bad"})
    monkeypatch.setattr(accounts, "current_account", lambda: "good")
    monkeypatch.setattr(accounts, "read_account_profile", profile)
    expected = str(accounts.login_required("bad"))
    assert json.loads(await dispatch("account_read", dict(view="accounts")))["results"] == [
        dict(account="good", current=True, name="Example", phone="123", status="recently"),
        dict(account="bad", current=False, error=expected),
    ]
    assert expected in await accounts.list_accounts()


@pytest.mark.asyncio
async def test_profile_decimal_id_is_not_a_phone(monkeypatch):
    import json
    from telethon import types
    from types import SimpleNamespace
    from telegram_mcp.tools import profile

    owner = types.User(8, phone="1234567")
    target = types.User(1234567)

    async def resolve(key, cl):
        return target if key == target.id else owner

    async def client(request):
        assert request.id.id == target.id
        return SimpleNamespace(users=[owner, target], full_user=SimpleNamespace(about="example"))

    monkeypatch.setattr(profile, "resolve_entity", resolve)
    monkeypatch.setattr(profile, "get_client", lambda account: client)
    result = json.loads(await dispatch("user_read", dict(user_id="1234567")))
    assert result["id"] == target.id and "partial" not in result


@pytest.mark.asyncio
async def test_nested_thumbnails_and_unformatted_contact_query(monkeypatch):
    import base64, json
    from telethon import types
    from telegram_mcp.tools import contacts, chats, profile

    user = types.User(
        7, first_name="Test  Two", photo=types.UserProfilePhoto(1, 2, stripped_thumb=b"\xff\xfe")
    )

    async def client(request):
        return types.contacts.Contacts([], 1, [user])

    for module in (contacts, chats, profile):
        monkeypatch.setattr(module, "get_client", lambda account: client)
    for name, args in [
        ("chat_read", dict(view="resolve", username="example")),
        ("account_read", dict(view="privacy")),
    ]:
        row = json.loads(await dispatch(name, args))["users"][0]
        assert base64.b64decode(row["photo"]["stripped_thumb"]["base64"]) == b"\xff\xfe"
    result = json.loads(await dispatch("account_read", dict(view="contacts", query="Test  Two")))
    assert result["results"][0]["name"] == "Test Two"


@pytest.mark.asyncio
async def test_basic_group_admins_and_title(monkeypatch):
    import json
    from types import SimpleNamespace
    from telethon import types
    from telegram_mcp.tools import groups

    class Client:
        async def get_participants(self, chat_id, filter):
            return [
                SimpleNamespace(id=p.user_id, participant=p)
                for p in (
                    types.ChatParticipantAdmin(1, 3, None),
                    types.ChatParticipant(2, 3, None),
                    types.ChatParticipantCreator(3),
                )
            ]

        async def __call__(self, request):
            assert request.rank == "Editor"

    async def resolve(identifier, client):
        return SimpleNamespace(id=identifier, title="Example")

    monkeypatch.setattr(groups, "get_client", lambda account: Client())
    monkeypatch.setattr(groups, "resolve_entity", resolve)
    rows = json.loads(await dispatch("chat_read", dict(view="admins", chat_id=-43)))["results"]
    assert [r["id"] for r in rows] == [1, 3] and all(r["rights"] is None for r in rows)
    result = json.loads(
        await dispatch(
            "member_manage",
            dict(
                action="set_admin",
                chat_id=-1000000000042,
                user_id=1,
                rights=["pin_messages"],
                rank="Editor",
            ),
        )
    )
    assert result["title"] == "Example" and result["updated"]


def test_peer_fields_normalized_before_legacy_renames():
    for group in TOOLS.values():
        for action, route in group.routes.items():
            for key in route.fields:
                many = key in {"user_ids", "chat_ids", "allow_users", "disallow_users"}
                if not many and key not in {
                    "user_id",
                    "chat_id",
                    "from_chat_id",
                    "username",
                    "phone",
                }:
                    continue
                destination = route.rename.get(key, key)
                for raw, expected in [
                    ("123", 123),
                    ("+123", 123),
                    ("  -123\n", -123),
                    ("-1000000000042", -1000000000042),
                    ("example", "example"),
                    ("@example", "@example"),
                ]:
                    if key in ("username", "phone"):
                        expected = raw
                    value = [raw, "example", 7] if many else raw
                    translated = arguments(group, route, {key: value}, None)
                    assert translated[destination] == (
                        [expected, "example", 7] if many else expected
                    ), (action, key, raw)


@pytest.mark.asyncio
async def test_out_of_range_peer_refused_before_lookup():
    for value in (str(2**63), "-" + "9" * 5000):
        result = await dispatch("member_add", dict(action="add", chat_id=7, user_ids=[1, value]))
        assert "64-bit" in result


@pytest.mark.asyncio
async def test_phone_punctuation_is_only_valid_in_phone_fields():
    phone = "(123) 456-7890"
    for tool, action in (("account_edit", "add_contact"), ("message_send", "contact")):
        group = TOOLS[tool]
        route = group.routes[action]
        assert (
            arguments(group, route, {"phone": phone}, None)[route.rename.get("phone", "phone")]
            == phone
        )
    result = await dispatch("member_add", dict(action="add", chat_id=7, user_ids=[1, phone]))
    assert "ID or a username" in result
