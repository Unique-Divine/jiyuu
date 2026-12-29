"""Fake Telegram for docker_smoke.py, which mounts this file into the container.

The container keeps its real encrypted store. Files in /tmp control the fake.
"""

import asyncio
import os
from pathlib import Path

from telethon import TelegramClient, errors, functions
from telethon.crypto.authkey import AuthKey
from telethon.tl.types import User


def note(name):
    with Path("/tmp", name).open("a") as log:
        log.write("x")


async def connect(self):
    note("connects")
    if self.session.auth_key is None:
        self.session.set_dc(2, "192.0.2.1", 443)
        self.session.auth_key = AuthKey(os.urandom(256))


async def request(self, request, *args, **kwargs):
    if isinstance(request, functions.updates.GetStateRequest):
        if Path("/tmp/revoked").exists():
            raise errors.AuthKeyUnregisteredError(request)
        if Path("/tmp/flood").exists():
            seconds = int(Path("/tmp/flood").read_text())
            raise errors.FloodWaitError(request, capture=seconds)


async def authorized(self):
    return True


async def get_me(self):
    slow = Path("/tmp/slow")
    if slow.exists():
        note("calls")
        await asyncio.sleep(float(slow.read_text()))
        note("finished")
    return User(id=self.api_id, first_name="Fake")


async def nothing(self, *args, **kwargs):
    return None


async def get_dialogs(self):
    return []


for name, fake in {
    "connect": connect,
    "is_user_authorized": authorized,
    "get_me": get_me,
    "disconnect": nothing,
    "get_dialogs": get_dialogs,
    "is_connected": lambda self: True,
    "__call__": request,
}.items():
    setattr(TelegramClient, name, fake)
