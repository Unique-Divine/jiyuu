"""Exercise both catalogs through MCP, comparing decoded requests on the loopback server."""

import json
from pathlib import Path
from contextlib import AsyncExitStack, asynccontextmanager

from mcp.types import TextContent, ListRootsResult, Root
from pydantic import FileUrl
import pytest
from fake_telegram import CatalogTelegram, USER_ID
from mcp.shared.memory import create_connected_server_and_client_session
import main  # noqa: F401
from telegram_mcp import runtime, inbox, server_info
from telegram_mcp.update_check import UpdateNotifier

CHANNEL = -1000000000042
# Independent migration cases. The second column is the advertised replacement.
PAIRS = """
mcp_info mcp_info
list_chats chat_list
get_chat chat_read view=info
get_full_chat chat_read view=full
resolve_username chat_read view=resolve
get_participants chat_read view=members
get_admins chat_read view=admins
get_banned_users chat_read view=banned
list_topics chat_read view=topics
get_recent_actions chat_read view=admin_log
get_history message_read view=messages
get_message_context message_read view=context
get_pinned_messages message_read view=pinned
get_scheduled_messages message_read view=scheduled
list_inline_buttons message_read view=buttons
get_media_info message_read view=media
get_message_reactions message_read view=reactions
get_message_read_by message_read view=readers
get_message_link message_read view=link
get_full_user user_read view=profile
get_user_photos user_read view=photos
get_common_chats user_read view=chats
search_global search kind=messages
search_public_chats search kind=people_and_chats
get_gif_search search kind=gifs
export_contacts account_read view=contacts
get_contact_ids account_read view=contact_ids
list_accounts account_read view=accounts
get_blocked_users account_read view=blocked
list_folders account_read view=folders
get_folder account_read view=folder
get_drafts account_read view=drafts
get_privacy_settings account_read view=privacy
get_sticker_sets account_read view=stickers
wait_for_new_message message_wait mode=new
wait_for_settled_message message_wait mode=settled
send_message message_send action=text
send_gif message_send action=gif
create_poll message_send action=poll
send_contact message_send action=contact
forward_message message_send action=forward
send_file file_send action=files
send_voice file_send action=voice
send_sticker file_send action=sticker
upload_file file_send action=upload
press_inline_button button_press
edit_message message_change action=edit
send_reaction message_change action=react
remove_reaction message_change action=unreact
pin_message message_change action=pin
unpin_message message_change action=unpin
unpin_all_messages message_change action=unpin_all
delete_messages_bulk message_delete action=messages
delete_scheduled_message message_delete action=scheduled
delete_chat_history history_clear
mark_as_read chat_organize action=mark_read
mute_chat chat_organize action=mute
unmute_chat chat_organize action=unmute
archive_chat chat_organize action=archive
unarchive_chat chat_organize action=unarchive
save_draft chat_organize action=save_draft
clear_draft chat_organize action=clear_draft
create_folder chat_organize action=create_folder
add_chat_to_folder chat_organize action=add_to_folder
remove_chat_from_folder chat_organize action=remove_from_folder
delete_folder chat_organize action=delete_folder
reorder_folders chat_organize action=reorder_folders
create_group chat_manage action=create_group
create_channel chat_manage action=create_channel
create_forum_topic chat_manage action=create_topic
subscribe_public_channel chat_manage action=join
join_chat_by_link chat_manage action=join_by_invite
leave_chat chat_manage action=leave
edit_chat_title chat_manage action=set_title
edit_chat_about chat_manage action=set_about
edit_chat_photo chat_manage action=set_photo
delete_chat_photo chat_manage action=remove_photo
toggle_slow_mode chat_manage action=set_slow_mode
enable_forum_topics chat_manage action=enable_topics
set_default_chat_permissions chat_manage action=set_permissions
invite_to_group member_add action=add
get_invite_link member_add action=invite_link
export_chat_invite member_add action=new_invite_link
ban_user member_manage action=ban
unban_user member_manage action=unban
edit_admin_rights member_manage action=set_admin
demote_admin member_manage action=remove_admin
update_profile account_edit action=set_profile
set_profile_photo account_edit action=set_photo
delete_profile_photo account_edit action=remove_photo
set_privacy_settings account_edit action=set_privacy
set_bot_commands account_edit action=set_bot_commands
add_contact account_edit action=add_contact
import_contacts account_edit action=import_contacts
delete_contact account_edit action=delete_contact
block_user account_edit action=block
unblock_user account_edit action=unblock
download_media media_download
get_chats chat_list
get_messages message_read view=messages
list_messages message_read view=messages
search_messages message_read view=messages
get_last_interaction message_read view=messages
get_me user_read view=profile
get_bot_info user_read view=profile
get_user_status user_read view=profile
get_contact_chats user_read view=chats
search_contacts search kind=people_and_chats
list_contacts account_read view=contacts
get_direct_chat_by_contact account_read view=contacts
reply_to_message message_send action=text
send_scheduled_message message_send action=text
send_album file_send action=files
forward_messages message_send action=forward
delete_message message_delete action=messages
promote_admin member_manage action=set_admin
import_chat_invite chat_manage action=join_by_invite
"""


def examples(tmp_path):
    def file(name):
        p = tmp_path / name
        p.write_bytes(b"test")
        return str(p)

    return dict(
        account="second",
        user_id=USER_ID,
        contact_id=USER_ID,
        chat_id=USER_ID,
        group_id=CHANNEL,
        channel=CHANNEL,
        from_chat_id=USER_ID,
        to_chat_id=CHANNEL,
        user_ids=[USER_ID],
        username="example",
        bot_username="example",
        message_id=7,
        message_ids=[7],
        gif_id=91,
        query="example",
        contact_query="example",
        search_query="example",
        page=2,
        page_size=1,
        limit=3,
        before_id=10,
        offset_topic=2,
        max_id=10,
        context_size=2,
        title="Example",
        about="Example",
        message="**sample**",
        new_text="**sample**",
        text="sample",
        parse_mode="html",
        chat_type="group",
        cursor="start",
        from_date="2025-01-01",
        to_date="2026-01-02",
        phone="+12025550101",
        phone_number="+12025550101",
        first_name="Example",
        last_name="User",
        vcard="example",
        folder_id=2,
        folder_ids=[2],
        chat_ids=[USER_ID],
        emoticon="📚",
        emoji="👍",
        hash="Example",
        link="https://t.me/+Example",
        file_path=file("one.txt"),
        file_paths=[file("one.txt"), file("two.txt")],
        caption="**sample**",
        voice=file("sample.ogg"),
        sticker=file("sample.webp"),
        photo=file("sample.jpg"),
        download=str(tmp_path / "out.pdf"),
        question="Example?",
        options=["Yes", "No"],
        close_date="2030-01-01T00:00:00Z",
        schedule_date=1893456000,
        until_date=1893456000,
        timeout=2,
        settle_ms=200,
        max_wait_ms=1250,
        key="status",
        allow_users=[USER_ID],
        disallow_users=[USER_ID],
        commands=[dict(command="help", description="Help")],
        reply_to_msg_id=7,
        rank="Editor",
        rights={"ban_users": False},
        icon_color=7322096,
        icon_emoji_id=91,
        seconds=30,
        history_messages=3,
        button_index=0,
        button_text="Yes",
        revoke=False,
    )


def legacy_args(name, schema, values, full):
    keys = set(schema["properties"] if full else schema.get("required", []))
    if name == "press_inline_button":
        keys = (
            {"button_index", "message_id", "chat_id", "account"}
            if full
            else {"button_text", "chat_id"}
        )
    if name == "update_profile":
        keys.add("first_name")
    if name == "add_contact":
        if full:
            keys.discard("phone")
        else:
            keys.add("phone")
    args = {k: values.get(k, True) for k in keys}
    for key in keys - values.keys() - {"contacts"}:
        spec = schema["properties"][key]
        assert any(item.get("type") == "boolean" for item in spec.get("anyOf", [spec])), (
            name,
            key,
        )
    if name == "import_contacts":
        args["contacts"] = [dict(phone=values["phone"], first_name="Example")]
    if (
        name
        in ("edit_chat_photo", "set_profile_photo", "send_voice", "send_sticker", "download_media")
        and "file_path" in args
    ):
        args["file_path"] = values[name.split("_")[-1] if name != "download_media" else "download"]
    if name in {
        "get_full_chat",
        "get_participants",
        "get_admins",
        "get_banned_users",
        "list_topics",
        "get_recent_actions",
        "get_message_link",
        "leave_chat",
        "edit_chat_title",
        "edit_chat_about",
        "edit_chat_photo",
        "delete_chat_photo",
        "toggle_slow_mode",
        "enable_forum_topics",
        "create_forum_topic",
        "set_default_chat_permissions",
        "ban_user",
        "unban_user",
        "edit_admin_rights",
        "get_invite_link",
        "export_chat_invite",
    }:
        args["chat_id"] = CHANNEL
    if full and name == "set_default_chat_permissions":
        args.update(invite_users=False, send_media=False)
    if full and name == "edit_admin_rights":
        args.update(anonymous=False, edit_messages=False)
    if name == "list_chats" and full:
        args.update(archived=False, limit=4)
    return args


RENAMES = dict(
    chat_type="type",
    unread_only="unread",
    unmuted_only="unmuted",
    page_size="limit",
    offset_topic="cursor",
    before_id="cursor",
    search_query="query",
    from_date="since",
    to_date="until",
    contact_query="query",
    parse_mode="format",
    message="text",
    new_text="text",
    question="text",
    multiple_choice="multiple",
    quiz_mode="quiz",
    close_date="close_at",
    phone_number="phone",
    to_chat_id="chat_id",
    file_paths="paths",
    file_path="path",
    caption="text",
    button_text="button",
    button_index="button",
    revoke="for_everyone",
    reply_to_msg_id="reply_to",
    no_webpage="no_preview",
    megagroup="supergroup",
    channel="chat_id",
    link="invite",
    hash="invite",
    seconds="slow_mode_seconds",
    until_date="expires_at",
    group_id="chat_id",
    key="privacy_key",
    schedule_date="send_at",
)
ADMIN = "change_info post_messages edit_messages delete_messages ban_users invite_users pin_messages manage_call manage_topics other".split()


def replacement(old, args, selector, schema):
    a = {RENAMES.get(k, k): v for k, v in args.items()}
    a.update(dict(s.split("=") for s in selector))
    if old in ("get_chats", "get_messages"):
        a.setdefault("page", 1)
        a.setdefault("limit", 20)
    if old in ("list_messages", "search_messages"):
        a.setdefault("limit", 20)
    if old == "get_last_interaction":
        a.update(chat_id=a.pop("contact_id"), limit=5)
    if old == "get_contact_chats":
        a["user_id"] = a.pop("contact_id")
    if old == "get_bot_info":
        a["user_id"] = a.pop("bot_username")
    if old == "get_full_user":
        a["user_id"] = a.pop("username")
    if old == "get_common_chats" and "max_id" in a:
        a["cursor"] = a.pop("max_id")
    if old == "search_contacts":
        a["limit"] = 50
    if old == "get_direct_chat_by_contact":
        a["with_chats"] = True
    if old == "reply_to_message":
        a["reply_to"] = a.pop("message_id")
    if old in ("send_scheduled_message", "send_album", "send_file", "edit_message"):
        a["format"] = "markdown"
    if old in ("forward_message", "delete_message"):
        a["message_ids"] = [a.pop("message_id")]
    if old == "forward_message":
        a.setdefault("expand_album", True)
    if old in ("delete_message", "delete_messages_bulk"):
        a.setdefault("for_everyone", True)
    if old == "delete_chat_history":
        if "max_id" in a:
            a["up_to_message_id"] = a.pop("max_id")
        else:
            a["all"] = True
    if old == "send_file":
        a["paths"] = [a.pop("path")]
    if old == "press_inline_button":
        a.setdefault("message_id", 7)
    if old == "wait_for_settled_message" and "max_wait_ms" in a:
        a["timeout"] = a.pop("max_wait_ms") / 1000
    if old == "toggle_slow_mode":
        a.setdefault("slow_mode_seconds", 0)
    if old == "set_privacy_settings" and "allow_users" not in a:
        a["everyone"] = True
    if old == "set_bot_commands":
        a["user_id"] = a.pop("bot_username")
    if old == "promote_admin":
        rights = a.pop("rights", {})
        a.update(rights=[k for k in ADMIN if rights.get(k, True)], rank="Admin")
    if old in ("set_default_chat_permissions", "edit_admin_rights"):
        flags = [
            k
            for k, v in schema["properties"].items()
            if v.get("type") == "boolean" and a.pop(k, v.get("default"))
        ]
        if old == "set_default_chat_permissions":
            a["members_may"] = flags
        elif flags:
            a["rights"] = flags
        else:
            a["action"] = "remove_admin"
    if old == "create_folder" and "groups" in a:
        a["include_types"] = [
            k for k in ("contacts", "non_contacts", "groups", "broadcasts", "bots") if a.pop(k)
        ]
        a["exclude"] = [k for k in ("muted", "read", "archived") if a.pop("exclude_" + k)]
    return a


def stable(value):
    """Keep request fields except per-send nonces and freshly allocated upload IDs."""
    if isinstance(value, list):
        return [stable(item) for item in value]
    if isinstance(value, dict):
        ignored = {"random_id"}
        if value.get("_") == "SaveFilePartRequest":
            ignored.add("file_id")
        if value.get("_") in ("Poll", "InputFile"):
            ignored.add("id")
        return {k: stable(v) for k, v in value.items() if k not in ignored}
    return value


def compare_requests(old, x, y):
    # Check the additional reads separately. The write must match in full.
    if old in ("delete_message", "delete_messages_bulk"):
        assert y.pop(-2) == {"_": "GetMessagesRequest", "id": [{"_": "InputMessageID", "id": 7}]}
    if old == "press_inline_button" and x[1]["_"] == "GetHistoryRequest":
        assert y.pop(1) == {"_": "GetMessagesRequest", "id": [{"_": "InputMessageID", "id": 7}]}
        x.pop(1)
    if old == "get_contact_chats":
        assert x.pop(1)["_"] == "GetDialogsRequest"
    if old in ("get_contact_chats", "get_common_chats") and x[-1]["max_id"] == 0:
        assert y.pop(1) == {
            "_": "GetPeerDialogsRequest",
            "peers": [{"_": "InputDialogPeer", "peer": {"_": "InputPeerSelf"}}],
        }
    if old == "get_user_status":
        assert y.pop() == {"_": "GetFullUserRequest", "id": {"_": "InputUserSelf"}}
    assert stable(x) == stable(y), old


def compare_answers(old, left, right, server, full):
    stamp = server.now.isoformat()
    if old == "download_media":
        for text in (left, right):
            assert text.startswith("Media downloaded to ")
            assert (
                Path(text.removeprefix("Media downloaded to ").removesuffix(".")).read_bytes()
                == server.file
            )
    elif old in ("delete_messages_bulk", "delete_message"):
        assert "Deleted 1 of 1" in left or "Message 7 deleted" in left
        assert right == "Deleted 1 of 1 messages from chat 4242 (message 7)."
    elif old == "forward_messages":
        assert left == "1 messages forwarded from 4242 to -1000000000042."
        assert right == "Message 7 forwarded from 4242 to -1000000000042."
    elif old in (
        "get_history",
        "list_messages",
        "search_messages",
        "get_messages",
        "get_last_interaction",
    ):
        page_two = old == "get_messages" and full
        row = dict(
            id=6 if page_two else 7,
            sender="Example",
            sender_id=USER_ID,
            date=stamp,
            out=True,
            text="second page" if page_two else "sample",
        )
        if not page_two:
            row.update(media="document: sample.pdf", buttons=["Yes"])
        assert json.loads(right) == dict(
            results=[row],
            chat_id=USER_ID,
            contact_id=USER_ID,
            contact_name="Example",
            next_cursor=6 if page_two else None,
        )
        if old == "get_messages":
            assert left.startswith(f"ID: {row['id']} | Example |") and left.endswith(
                f"Message: {row['text']}"
            )
        elif old == "get_last_interaction":
            assert json.loads(left)["results"] == [
                {"from": "You", "text": row["text"], "date": stamp}
            ]
        else:
            (before,) = json.loads(left)["results"]
            assert before.items() <= row.items()
    elif old == "get_admins":
        (before,) = json.loads(left)["results"]
        assert json.loads(right) == {
            "results": [
                dict(
                    before,
                    rank="Editor",
                    rights=["pin_messages"],
                    unsupported_rights=["post_stories"],
                )
            ]
        }
    elif old in ("get_contact_chats", "get_common_chats"):
        rows = [dict(chat_id=CHANNEL, title="Example", type="Supergroup", username=None)]
        if old == "get_contact_chats" or not full:
            rows.insert(0, dict(chat_id=USER_ID, type="Private", unread=2))
        assert json.loads(right) == dict(
            results=rows, contact_id=USER_ID, contact_name="Example", next_cursor=None
        )
        if old == "get_contact_chats":
            assert all(
                a.items() <= b.items()
                for a, b in zip(json.loads(left)["results"], rows, strict=True)
            )
        else:
            assert left == "Chat ID: -1000000000042, Title: Example, Type: Supergroup"
    elif old in ("list_chats", "get_chats"):
        before = json.loads(left)["results"]
        after = json.loads(right)["results"]
        assert [r["chat_id"] for r in after] == (
            [CHANNEL] if full else [-43, CHANNEL, USER_ID, -44]
        )
        for a, b in zip(before, after, strict=True):
            assert a.items() <= b.items()
            assert b["title"] == a.get("title", a.get("name"))
        if full and old == "list_chats":
            assert left == right and after[0]["unread"] == 4 and after[0]["about"] == "Example"
    elif old == "list_topics":
        assert json.loads(right) == dict(json.loads(left), next_cursor="37:7:1767225600")
        assert json.loads(right)["results"] == [
            dict(
                id=37,
                title="Example topic",
                unread=2,
                closed=False,
                hidden=False,
                last_activity=stamp,
            )
        ]
    elif old in ("get_message_reactions", "get_message_read_by", "get_drafts"):
        assert left == right
        key, expected = {
            "get_message_read_by": ("read_by", dict(user_id=server.other.id, read_at=stamp)),
            "get_message_reactions": ("reactions", dict(user_id=USER_ID, emoji="👍", date=stamp)),
            "get_drafts": (
                "drafts",
                dict(
                    peer_id=USER_ID,
                    message="Draft",
                    date=stamp,
                    no_webpage=True,
                    reply_to_msg_id=None,
                ),
            ),
        }[old]
        assert json.loads(right)[key] == [expected] and json.loads(right)["count"] == 1
    elif old == "get_scheduled_messages":
        assert "ID: 7" in left and stamp in left and "Text: sample" in left
        assert json.loads(right) == dict(
            results=[dict(id=7, date=stamp, text="sample")], chat_id=USER_ID, count=1
        )
    elif old == "get_message_link":
        link = "https://t.me/example/7"
        html = "<b>Message seven</b>"
        assert left == f"Link: {link}\nHTML: {html}"
        assert json.loads(right) == dict(link=link, html=html)
    elif old == "get_media_info":
        assert json.loads(right) == {"media": left}
    elif old == "get_contact_ids":
        assert left == "Contact IDs: 4242, 0" and json.loads(right) == [USER_ID, 0]
    elif old == "export_contacts":
        assert json.loads(right) == dict(results=json.loads(left))
    elif old in ("get_full_user", "get_invite_link"):
        added = {"status": "None"} if old == "get_full_user" else {"created": True}
        assert json.loads(right) == dict(json.loads(left), **added)
    elif old == "get_user_status":
        assert json.loads(right)["status"] == left
    elif old == "get_bot_info":
        bot = json.loads(left)["bot_info"]
        user = json.loads(right)
        assert bot == dict(
            id=user["id"],
            username=user["username"],
            first_name=user["first_name"],
            last_name=user["last_name"],
            is_bot=user["bot"],
            verified=user["verified"],
            about=user["bio"],
        )
    elif old in ("promote_admin", "edit_admin_rights"):
        before = json.loads(left)
        flag = "demoted" if old == "edit_admin_rights" and not full else "updated"
        assert json.loads(right) == {
            flag: True,
            "chat_id": before["chat_id"],
            "user_id": before["user_id"],
            "title": "Example",
        }
    elif old == "list_accounts":
        assert left.splitlines() == [
            "test (current): Example (+N/A) — unknown",
            "second: Example (+N/A) — unknown",
        ]
        assert json.loads(right)["results"] == [
            dict(account=k, current=k == "test", name="Example", phone="N/A", status="unknown")
            for k in ("test", "second")
        ]
    elif old == "resolve_username":
        resolved = json.loads(right)
        assert (
            resolved["peer"] == {"_": "PeerUser", "user_id": USER_ID}
            and f"user_id={USER_ID}" in left
        )
        assert resolved["users"][0]["username"] == "example" and "username='example'" in left
    elif old == "get_privacy_settings":
        assert "PrivacyValueAllowAll" in left
        assert json.loads(right) == {
            "_": "PrivacyRules",
            "rules": [{"_": "PrivacyValueAllowAll"}],
            "chats": [],
            "users": [],
        }
    elif old in ("list_contacts", "search_contacts", "get_direct_chat_by_contact"):
        expected = [dict(id=USER_ID, name="Example", type="user", username="example")]
        if old == "list_contacts":
            expected.append(
                dict(id=server.contact.id, name="Contact", type="user", phone=str(server.other.id))
            )
        if old == "get_direct_chat_by_contact":
            expected[0].update(chat_id=USER_ID, unread=2)
        assert json.loads(right) == (
            expected if old == "search_contacts" else dict(results=expected)
        )
        for a, b in zip(json.loads(left)["results"], expected, strict=True):
            name = a.pop("contact", None) or a.pop("name")
            assert name.removesuffix(" None") == b["name"] and a.items() <= b.items()
    else:
        assert left == right, old
        if full and old in ("get_participants", "search_global"):
            assert json.loads(right)["results"][0]["id"] == (
                server.other.id if old == "get_participants" else 600
            )


@asynccontextmanager
async def account(monkeypatch, label):
    server = CatalogTelegram()
    await server.start()
    client = server.client()
    monkeypatch.setitem(runtime.clients, label, client)
    try:
        await client.connect()
        assert client.session
        client.session.process_entities([server.user, server.channel, server.other, server.basic])
        yield server
    finally:
        await client.disconnect()
        await server.stop()


@pytest.mark.asyncio
async def test_parity(tmp_path, monkeypatch):
    # Only the MCP client grants access. A server fallback would hide lost context.
    monkeypatch.setattr(runtime, "SERVER_ALLOWED_ROOTS", [])
    monkeypatch.setattr(server_info, "_notifier", UpdateNotifier(lambda: None))
    monkeypatch.setattr(server_info, "live_update_check", lambda identity, env: None)
    values = examples(tmp_path)
    schemas = {t.name: t.parameters for t in runtime.mcp._tool_manager.list_tools()}
    assert set(schemas) == {line.split()[0] for line in PAIRS.strip().splitlines()}
    async with AsyncExitStack() as stack:
        servers = {
            label: await stack.enter_async_context(account(monkeypatch, label))
            for label in ("test", "second")
        }
        server = servers["test"]
        # Start with an empty inbox. Record the actual deadline before
        # delivering a burst, so a dropped timeout can't stall the suite.
        waits = []

        async def deliver(box, timeout):
            waits.append(timeout)
            for label in servers:
                inbox.record(label, USER_ID, 7, "Example", None)
                burst = box.chats[label, USER_ID]
                burst.first_ts -= 10
                burst.last_ts -= 10

        monkeypatch.setattr(inbox.Inbox, "wait", deliver)

        async def roots(context):
            return ListRootsResult(roots=[Root(uri=FileUrl(tmp_path.as_uri()))])

        async with create_connected_server_and_client_session(
            runtime.mcp._mcp_server, list_roots_callback=roots
        ) as session:

            async def call(name, args):
                label = args.get("account", "test")
                for endpoint in servers.values():
                    endpoint.requests.clear()
                for box in inbox._open:
                    box.chats.clear()
                waits.clear()
                r = await session.call_tool(name, args)
                assert isinstance(r.content[0], TextContent)
                assert not r.isError and not r.content[0].text.startswith(
                    ('{"error":', "Error")
                ), (name, r.content[0].text)
                if name.startswith("wait_") or name == "message_wait":
                    expected = args.get("timeout", args.get("max_wait_ms", 50000) / 1000)
                    assert len(waits) == 1 and waits[0] == pytest.approx(expected, abs=0.1)
                if name not in ("mcp_info", "list_accounts") and args.get("view") != "accounts":
                    assert not any(
                        endpoint.requests for key, endpoint in servers.items() if key != label
                    ), name
                return r.content[0].text, servers[label].requests.copy()

            for full in (False, True):
                for line in PAIRS.strip().splitlines():
                    old, new, *selector = line.split()
                    schema = schemas[old]
                    args = legacy_args(old, schema, values, full)
                    target = replacement(old, args, selector, schema)
                    left, x = await call(old, args)
                    right, y = await call(new, target)
                    assert x or old in (
                        "mcp_info",
                        "wait_for_new_message",
                        "wait_for_settled_message",
                    ), old
                    if old == "edit_message":
                        assert y[-1]["message"] == "sample" and y[-1]["entities"] == [
                            {"_": "MessageEntityBold", "offset": 0, "length": 6}
                        ]
                    compare_requests(old, x, y)
                    compare_answers(old, left, right, server, full)
            # A signed string and its integer must target the same peer, even
            # when another contact has the digits of that ID as a phone number.
            digits = str(server.other.id)
            for destination in (
                server.other.id,
                digits,
                f"+{digits}",
                f" {digits} ",
                f"{digits}\n",
            ):
                poll = dict(chat_id=destination, options=["One", "Two"])
                left, x = await call("create_poll", dict(poll, question="Example?"))
                right, y = await call("message_send", dict(poll, action="poll", text="Example?"))
                compare_requests("create_poll", x, y)
                assert left == right and [item["_"] for item in y] == [
                    "GetUsersRequest",
                    "SendMediaRequest",
                ]
                assert y[-1]["peer"] == dict(
                    _="InputPeerUser", user_id=server.other.id, access_hash=2
                )
            for destination in ("123-456-7890", "(123) 456 7890", "+123 456 7890"):
                for endpoint in servers.values():
                    endpoint.requests.clear()
                refused = await session.call_tool(
                    "message_send",
                    dict(
                        action="poll", chat_id=destination, text="Example?", options=["One", "Two"]
                    ),
                )
                assert not any(endpoint.requests for endpoint in servers.values())
                assert isinstance(refused.content[0], TextContent)
                assert "ID or a username" in refused.content[0].text
            for view in ("topics", "full"):
                first, x = await call("chat_read", dict(view=view, chat_id=CHANNEL))
                second, y = await call("chat_read", dict(view=view, chat_id=str(CHANNEL)))
                assert x == y and first == second and x[0]["_"] == "GetChannelsRequest"
            for extra in ({}, {"history_messages": 3}):
                left, x = await call(
                    "invite_to_group", dict(group_id=-43, user_ids=[USER_ID], **extra)
                )
                right, y = await call(
                    "member_add", dict(action="add", chat_id=-43, user_ids=[USER_ID], **extra)
                )
                assert left == right and x == y
                assert y[-1]["_"] == "AddChatUserRequest" and y[-1]["fwd_limit"] == extra.get(
                    "history_messages", 0
                )
            server.dated = True
            for extra, expected in [
                ({}, [7, 8]),
                (dict(search_query="sample", to_date="2026-01-02"), [7]),
            ]:
                args = dict(chat_id=USER_ID, from_date="2025-01-01", **extra)
                target = replacement(
                    "list_messages", args, ["view=messages"], schemas["list_messages"]
                )
                if not extra:
                    target["order"] = "oldest"
                left, x = await call("list_messages", args)
                right, y = await call("message_read", target)
                assert x == y
                for text in (left, right):
                    assert [item["id"] for item in json.loads(text)["results"]] == expected
            server.dated = False
            members = [USER_ID, server.other.id]
            left, x = await call("invite_to_group", dict(group_id=CHANNEL, user_ids=members))
            right, y = await call(
                "member_add", dict(action="add", chat_id=CHANNEL, user_ids=members)
            )
            assert x == y and left == right
            assert json.loads(right)["invited"] == 1 and len(json.loads(right)["not_added"]) == 1
            server.empty = True
            left, x = await call("get_history", dict(chat_id=USER_ID))
            right, y = await call("message_read", dict(chat_id=USER_ID))
            assert x == y and json.loads(left)["results"] == json.loads(right)["results"] == []
            for old, new, args, key in [
                ("get_chats", "chat_list", {}, "results"),
                ("list_topics", "chat_read", dict(chat_id=CHANNEL), "results"),
                (
                    "get_message_read_by",
                    "message_read",
                    dict(chat_id=USER_ID, message_id=7),
                    "read_by",
                ),
                (
                    "get_message_reactions",
                    "message_read",
                    dict(chat_id=USER_ID, message_id=7),
                    "reactions",
                ),
                ("get_drafts", "account_read", {}, "drafts"),
            ]:
                line = next(line for line in PAIRS.splitlines() if line.startswith(old + " "))
                target = replacement(old, args, line.split()[2:], schemas[old])
                left, x = await call(old, args)
                right, y = await call(new, target)
                assert (
                    x == y
                    and left.startswith(("No ", "Page out of range"))
                    and json.loads(right)[key] == []
                )
            server.empty = False
            server.errors["GetFullUserRequest"] = (400, "USER_ID_INVALID")
            status, x = await call("get_user_status", dict(user_id=USER_ID))
            partial, y = await call("user_read", dict(user_id=str(USER_ID)))
            compare_requests("get_user_status", x, y)
            assert json.loads(partial)["partial"] and json.loads(partial)["status"] == status
            for order in ("newest", "oldest"):
                result, trace = await call(
                    "message_read",
                    dict(
                        chat_id=USER_ID,
                        order=order,
                        since="1800-01-01",
                        until="2038-01-19T03:14:07Z",
                    ),
                )
                assert trace[-1]["offset_date"].timestamp() == 0
                assert json.loads(result)["results"][0]["id"] == 7
