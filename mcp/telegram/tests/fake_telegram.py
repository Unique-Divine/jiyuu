"""A Telegram server on 127.0.0.1 that speaks real MTProto to real Telethon.

It answers the few requests that the connection tests send, and it can go
silent, refuse requests, stall, or vanish.
"""

from __future__ import annotations

import asyncio
import datetime
import os
import struct
import time
from hashlib import sha256
from zlib import crc32

from telethon import types
from telethon.crypto import AES, AuthKey
from telethon.extensions import BinaryReader
from telethon.network import ConnectionTcpFull
from telethon.network.mtprotostate import MTProtoState
from telethon.sessions import StringSession
from telethon.tl.core import GzipPacked, MessageContainer

from telegram_mcp.request_policy import PolicyTelegramClient

KEY = os.urandom(256)
USER_ID = 4242
VECTOR = 0x1CB5C415
RPC_RESULT = 0xF35C6D01
RPC_ERROR = 0x2144CA19


class DistantConnection(ConnectionTcpFull):
    """Takes as long to open as a real one. Without this, calls never overlap a connect."""

    async def _connect(self, *args, **kwargs):
        await asyncio.sleep(0.05)
        return await super()._connect(*args, **kwargs)


def _vector(*items) -> bytes:
    return struct.pack("<Ii", VECTOR, len(items)) + b"".join(bytes(item) for item in items)


class FakeTelegram:
    def __init__(self) -> None:
        self.search_offsets: list[tuple[int, int, int, int]] = []
        self.stall_search = False
        self.port = 0
        self.connections = 0
        # Names of the requests that arrived, in order.
        self.seen: list[str] = []
        # Request names that get no answer. "*" silences everything.
        self.silent: set[str] = set()
        # Request name -> (code, message) to refuse it with.
        self.errors: dict[str, tuple[int, str]] = {}
        # Reply to every packet with this transport error, such as 404.
        self.transport_error: int | None = None
        # Private messages to hand over when the client asks what it missed.
        self.missed: list[str] = []
        # Requests to answer with something Telethon can't parse.
        self.unreadable: set[str] = set()
        self.file = b"abc" * 4096
        self.writers: list[asyncio.StreamWriter] = []
        self._server: asyncio.Server | None = None
        self._last_id = 0

    async def start(self) -> None:
        # A small limit lets a paused reader fill the client's send buffer.
        self._server = await asyncio.start_server(self._handle, "127.0.0.1", self.port, limit=1024)
        self.port = self._server.sockets[0].getsockname()[1]

    async def stop(self) -> None:
        if self._server is not None:
            self._server.close()
        self.drop()

    def drop(self) -> None:
        """Break every open connection."""
        for writer in self.writers:
            writer.transport.abort()
        self.writers.clear()

    def client(self) -> PolicyTelegramClient:
        session = StringSession()
        session.set_dc(2, "127.0.0.1", self.port)
        session.auth_key = AuthKey(KEY)
        return PolicyTelegramClient(
            session,
            1,
            "x",
            timeout=2,
            retry_delay=0,
            flood_sleep_threshold=60,
            connection=DistantConnection,
        )

    async def _handle(self, reader, writer) -> None:
        self.writers.append(writer)
        sequence = 0
        counted = False
        try:
            while True:
                size = struct.unpack("<i", await reader.readexactly(4))[0]
                packet = (await reader.readexactly(size - 4))[4:-4]
                if not counted:
                    # Other programs may probe a new local port without
                    # speaking MTProto, so only count real clients.
                    counted = True
                    self.connections += 1
                if self.transport_error is not None:
                    self._write(writer, sequence, struct.pack("<i", -self.transport_error))
                    sequence += 1
                    continue
                key, iv = MTProtoState._calc_key(KEY, packet[8:24], True)
                plain = BinaryReader(AES.decrypt_ige(packet[24:], key, iv))
                salt, session = plain.read_long(), plain.read_long()
                message_id, _, length = plain.read_long(), plain.read_int(), plain.read_int()
                for each_id, request in self._parse(message_id, plain.read(length)):
                    answer = self._answer(each_id, request)
                    if answer is None:
                        continue
                    self._last_id = max(self._last_id + 4, (int(time.time()) << 32) | 1)
                    data = struct.pack("<qqqii", salt, session, self._last_id, 1, len(answer))
                    data += answer
                    data += os.urandom(-(len(data) + 12) % 16 + 12)
                    message_key = sha256(KEY[96:128] + data).digest()[8:24]
                    key, iv = MTProtoState._calc_key(KEY, message_key, False)
                    key_id = struct.pack("<Q", AuthKey(KEY).key_id)
                    self._write(
                        writer, sequence, key_id + message_key + AES.encrypt_ige(data, key, iv)
                    )
                    sequence += 1
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            writer.close()

    @staticmethod
    def _write(writer, sequence: int, body: bytes) -> None:
        packet = struct.pack("<ii", len(body) + 12, sequence) + body
        writer.write(packet + struct.pack("<I", crc32(packet)))

    def _parse(self, message_id: int, raw: bytes) -> list:
        constructor = struct.unpack("<I", raw[:4])[0]
        if constructor == MessageContainer.CONSTRUCTOR_ID:
            reader = BinaryReader(raw[4:])
            found = []
            for _ in range(reader.read_int()):
                each_id, _, length = reader.read_long(), reader.read_int(), reader.read_int()
                found += self._parse(each_id, reader.read(length))
            return found
        if constructor == GzipPacked.CONSTRUCTOR_ID:
            return self._parse(message_id, GzipPacked.read(BinaryReader(raw)))
        return [(message_id, BinaryReader(raw).tgread_object())]

    def _difference(self, now):
        if not self.missed:
            return types.updates.DifferenceEmpty(now, 1)
        messages: list[types.MessageEmpty | types.Message | types.MessageService] = [
            types.Message(10 + index, types.PeerUser(7), now, text)
            for index, text in enumerate(self.missed)
        ]
        self.missed = []
        return types.updates.Difference(
            messages,
            [],
            [],
            [],
            [types.User(7, access_hash=7, first_name="Sender")],
            types.updates.State(2, 1, now, 1, 0),
        )

    def _answer(self, message_id: int, request) -> bytes | None:
        name = type(request).__name__
        self.seen.append(name)
        if name == "MsgsAck" or name in self.silent or "*" in self.silent:
            return None
        if name == "PingRequest":
            return bytes(types.Pong(message_id, request.ping_id))
        now = datetime.datetime.now(datetime.timezone.utc)
        if name in self.errors:
            code, message = self.errors[name]
            body = struct.pack("<Ii", RPC_ERROR, code) + types.NearestDc.serialize_bytes(message)
        elif name in self.unreadable:
            body = struct.pack("<I", 0xDEADBEEF)
        elif name == "SearchGlobalRequest":
            now = getattr(self, "now", now)
            self.search_offsets.append(
                (
                    request.limit,
                    getattr(request.offset_peer, "channel_id", 0),
                    request.offset_id,
                    request.offset_rate,
                )
            )
            channels: list[types.TypeChat] = [
                types.Channel(
                    id=i, title="Example", photo=types.ChatPhotoEmpty(), date=now, access_hash=i
                )
                for i in (7, 8)
            ]
            rows: list[types.TypeMessage] = [
                types.Message(1, types.PeerChannel(7), now, "first")
            ] + [types.Message(i, types.PeerChannel(8), now, "next") for i in range(600, 499, -1)]
            start = 0 if not request.offset_id or self.stall_search else 602 - request.offset_id
            body = bytes(
                types.messages.MessagesSlice(
                    count=len(rows),
                    messages=rows[start : start + request.limit],
                    topics=[],
                    chats=channels,
                    users=[],
                    next_rate=12,
                )
            )
        elif name == "GetFileRequest":
            body = bytes(
                types.upload.File(
                    types.storage.FileJpeg(),
                    0,
                    self.file[request.offset : request.offset + request.limit],
                )
            )
        elif name == "GetStateRequest":
            body = bytes(types.updates.State(1, 1, now, 1, 0))
        elif name == "GetDifferenceRequest":
            body = bytes(self._difference(now))
        elif name == "GetUsersRequest":
            body = _vector(types.User(USER_ID, is_self=True, access_hash=1, first_name="Test"))
        elif name == "GetDialogsRequest":
            body = bytes(types.messages.Dialogs([], [], [], []))
        elif name in ("SendMessageRequest", "InviteToChannelRequest"):
            body = bytes(types.UpdatesTooLong())
        else:
            body = bytes(types.NearestDc("XX", 2, 2))
        return struct.pack("<Iq", RPC_RESULT, message_id) + body


class CatalogTelegram(FakeTelegram):
    """Deterministic replies and decoded wire requests for the public/legacy pairs."""

    def __init__(self):
        super().__init__()
        self.requests = []
        self.now = datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)
        self.user = types.User(
            USER_ID,
            is_self=True,
            access_hash=1,
            first_name="Example",
            username="example",
            bot=True,
            bot_info_version=1,
        )
        self.channel = types.Channel(
            42,
            "Example",
            types.ChatPhotoEmpty(),
            self.now,
            megagroup=True,
            forum=True,
            access_hash=42,
        )
        self.document = types.Document(
            91,
            1,
            b"ref",
            self.now,
            "application/pdf",
            len(self.file),
            2,
            [types.DocumentAttributeFilename("sample.pdf")],
        )
        self.empty = False
        self.other = types.User(1234567890, access_hash=2, first_name="Second")
        self.contact = types.User(
            2222, access_hash=9, first_name="Contact", phone=str(self.other.id)
        )
        self.basic = types.Chat(43, "Basic", types.ChatPhotoEmpty(), 3, self.now, 1)
        self.dated = False

    def _parse(self, message_id, raw):
        from telegram_mcp.tools.chats import GetForumTopicsRequest

        if struct.unpack("<I", raw[:4])[0] == GetForumTopicsRequest.CONSTRUCTOR_ID:
            return [(message_id, GetForumTopicsRequest.from_reader(BinaryReader(raw[4:])))]
        return super()._parse(message_id, raw)

    def _answer(self, message_id, request):
        name = type(request).__name__
        if name in ("MsgsAck", "PingRequest", "InvokeWithLayerRequest", "GetStateRequest"):
            return super()._answer(message_id, request)
        self.requests.append(request.to_dict())
        if name in self.errors or name in ("GetFileRequest", "SearchGlobalRequest"):
            return super()._answer(message_id, request)
        body = self._result(name, request)
        return struct.pack("<Iq", RPC_RESULT, message_id) + bytes(body)

    def _result(self, name, request):
        from telethon import functions

        t = types
        user = self.user
        channel = self.channel
        now = self.now
        updates = t.Updates([], [user], [channel], now, 1)
        peer = t.PeerUser(USER_ID)
        message = t.Message(
            7,
            peer,
            now,
            "sample",
            from_id=peer,
            media=t.MessageMediaDocument(document=self.document),
            reply_markup=t.ReplyInlineMarkup(
                [
                    t.KeyboardInlineButtonRow(
                        [t.KeyboardInlineButton("Yes", t.InlineButtonTypeCallback(b"yes"))]
                    )
                ]
            ),
        )
        rows: list[types.TypeMessage] = [] if self.empty else [message]
        if name == "GetUsersRequest":
            return _vector(
                *(
                    self.other if getattr(item, "user_id", None) == self.other.id else user
                    for item in request.id
                )
            )
        if name == "GetChatsRequest":
            return t.messages.Chats([self.basic])
        if name == "GetChannelsRequest":
            return t.messages.Chats([channel])
        if name == "ResolveUsernameRequest":
            return t.contacts.ResolvedPeer(peer, [], [user])
        if name == "GetFullUserRequest":
            return t.users.UserFull(
                t.UserFull(USER_ID, t.PeerSettings(), t.PeerNotifySettings(), 2, about="Example"),
                [],
                [user],
            )
        if name == "GetFullChannelRequest":
            return t.messages.ChatFull(
                t.ChannelFull(
                    42, "Example", 0, 0, 0, t.PhotoEmpty(1), t.PeerNotifySettings(), [], 1
                ),
                [channel],
                [user],
            )
        if name == "GetParticipantsRequest":
            admin = t.ChannelParticipantAdmin(
                USER_ID,
                USER_ID,
                now,
                t.ChatAdminRights(pin_messages=True, post_stories=True),
                rank="Editor",
            )
            if isinstance(request.filter, t.ChannelParticipantsAdmins):
                return t.channels.ChannelParticipants(1, [admin], [], [user])
            members: list[types.TypeChannelParticipant] = [
                admin,
                t.ChannelParticipant(self.other.id, now),
            ]
            return t.channels.ChannelParticipants(
                2, members[request.offset : request.offset + request.limit], [], [user, self.other]
            )
        if name == "GetAdminLogRequest":
            return t.channels.AdminLogResults([], [], [])
        if name == "GetCommonChatsRequest":
            return t.messages.Chats([channel])
        if name in ("GetDialogsRequest", "GetPeerDialogsRequest"):

            def dialog(destination, mid, unread):
                return t.Dialog(destination, mid, 0, 0, unread, 0, 0, 0, t.PeerNotifySettings())

            direct = dialog(peer, 7, 2)
            if name == "GetPeerDialogsRequest":
                return t.messages.PeerDialogs(
                    [direct], [message], [], [user], t.updates.State(1, 1, now, 1, 0)
                )
            if self.empty:
                return t.messages.Dialogs([], [], [], [])
            basic = t.PeerChat(43)
            group = t.PeerChannel(42)
            muted = dialog(t.PeerChat(44), 6, 1)
            muted.notify_settings.mute_until = datetime.datetime.now(
                datetime.timezone.utc
            ) + datetime.timedelta(days=1)
            return t.messages.Dialogs(
                [dialog(basic, 9, 0), dialog(group, 8, 4), direct, muted],
                [
                    t.Message(9, basic, now, "read"),
                    t.Message(8, group, now, "unread"),
                    message,
                    t.Message(6, muted.peer, now, "muted"),
                ],
                [self.basic, channel, t.Chat(44, "Muted", t.ChatPhotoEmpty(), 3, now, 1)],
                [user],
            )
        if name == "GetDialogFiltersRequest":
            return t.messages.DialogFilters(
                [
                    t.DialogFilter(
                        2, t.TextWithEntities("Example", []), [], [t.InputPeerUser(USER_ID, 1)], []
                    )
                ]
            )
        if name == "GetForumTopicsRequest":
            if self.empty:
                return t.messages.ForumTopics(0, [], [], [], [], 1)
            topic = t.ForumTopic(
                37,
                now,
                t.PeerChannel(42),
                "Example topic",
                123,
                7,
                0,
                0,
                2,
                0,
                0,
                0,
                peer,
                t.PeerNotifySettings(),
            )
            return t.messages.ForumTopics(1, [topic], [message], [channel], [user], 1)
        if name == "GetContactsRequest":
            return t.contacts.Contacts([], 2, [user, self.contact])
        if name == "GetContactIDsRequest":
            return struct.pack("<Iiqq", VECTOR, 2, USER_ID, 0)
        if name == "GetBlockedRequest":
            return t.contacts.Blocked([], [], [user])
        if name == "ImportContactsRequest":
            return t.contacts.ImportedContacts([t.ImportedContact(USER_ID, 0)], [], [], [user])
        if name == "GetPrivacyRequest":
            return t.account.PrivacyRules([t.PrivacyValueAllowAll()], [], [])
        if name == "DeletePhotosRequest":
            return _vector()
        if name == "GetUserPhotosRequest":
            return t.photos.Photos([t.Photo(5, 5, b"photo", now, [], 2)], [])
        if name == "GetAllStickersRequest":
            return t.messages.AllStickers(0, [])
        if name == "GetInlineBotResultsRequest":
            gif = t.BotInlineMediaResult(
                "one", "gif", t.BotInlineMessageText("example"), document=self.document
            )
            return t.messages.BotResults(1, [gif], 60, [user])
        if name == "GetBotCallbackAnswerRequest":
            return t.messages.BotCallbackAnswer(0, message="ok")
        if name == "GetMessageReadParticipantsRequest":
            return _vector() if self.empty else _vector(t.ReadParticipantDate(self.other.id, now))
        if name == "GetAllDraftsRequest" and not self.empty:
            updates.updates.append(
                t.UpdateDraftMessage(peer, t.DraftMessage("Draft", now, no_webpage=True))
            )
        if name == "GetMessageReactionsListRequest":
            if self.empty:
                return t.messages.MessageReactionsList(0, [], [], [])
            return t.messages.MessageReactionsList(
                1, [t.MessagePeerReaction(peer, now, t.ReactionEmoji("👍"))], [], [user]
            )
        if name == "ExportMessageLinkRequest":
            return t.ExportedMessageLink("https://t.me/example/7", "<b>Message seven</b>")
        if name == "ExportChatInviteRequest":
            return t.ChatInviteExported("https://t.me/+Example", USER_ID, now)
        if name == "CheckChatInviteRequest":
            return t.ChatInviteAlready(channel)
        if name == "SearchRequest" and isinstance(request, functions.contacts.SearchRequest):
            return t.contacts.Found([], [peer], [], [user])
        if name in (
            "GetMessagesRequest",
            "GetHistoryRequest",
            "GetScheduledHistoryRequest",
            "SearchRequest",
        ):
            if self.dated and name in ("SearchRequest", "GetHistoryRequest"):
                rows = [
                    t.Message(8, peer, now.replace(year=2027), "after", from_id=peer),
                    message,
                    t.Message(6, peer, now.replace(year=2024), "before", from_id=peer),
                ]
            elif name == "GetHistoryRequest" and request.add_offset == 1:
                rows = [t.Message(6, peer, now, "second page", from_id=peer)]
            if name == "GetMessagesRequest":
                rows = [
                    message if item.id == 7 else t.MessageEmpty(item.id) for item in request.id
                ]
            return t.messages.Messages(rows, [], [], [user])
        if name in ("CreateChatRequest", "InviteToChannelRequest"):
            missing = [t.MissingInvitee(self.other.id)] if len(request.users) > 1 else []
            return t.messages.InvitedUsers(updates, missing)
        if name == "DeleteHistoryRequest":
            return t.messages.AffectedHistory(1, 1, 0)
        if name == "DeleteMessagesRequest":
            return t.messages.AffectedMessages(1, 1)
        if name == "UploadMediaRequest":
            return t.MessageMediaDocument(document=self.document)
        if name in (
            "SaveFilePartRequest",
            "SaveDraftRequest",
            "UpdateDialogFilterRequest",
            "UpdateDialogFiltersOrderRequest",
            "EditChatAboutRequest",
            "UpdateNotifySettingsRequest",
            "BlockRequest",
            "UnblockRequest",
            "SetBotCommandsRequest",
        ):
            return struct.pack("<I", 0x997275B5)
        if name in (
            "ForwardMessagesRequest",
            "SendMediaRequest",
            "SendMessageRequest",
            "SendMultiMediaRequest",
            "EditMessageRequest",
        ):
            ids = getattr(request, "random_id", None)
            if name == "SendMultiMediaRequest":
                ids = [item.random_id for item in request.multi_media]
            for i, rand in enumerate(ids if isinstance(ids, list) else [ids]):
                msg = t.Message(7 + i, peer, now, "sample", out=True)
                if rand is not None:
                    updates.updates.append(t.UpdateMessageID(7 + i, rand))
                updates.updates.append(t.UpdateNewMessage(msg, 1, 1))
        return updates
