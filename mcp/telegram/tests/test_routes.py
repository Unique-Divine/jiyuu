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
