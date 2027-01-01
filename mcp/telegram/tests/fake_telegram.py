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
