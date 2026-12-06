import json
import os

import pytest
from telethon.sessions import StringSession

from telegram_mcp import entrypoint, migrate, session_store
from test_session_store import demo_profile


@pytest.mark.asyncio
async def test_inherited_logins_are_verified_and_created_once(monkeypatch, tmp_path):
    monkeypatch.setenv("BOKU_HOME", str(tmp_path / "boku"))
    for key in os.environ.copy():
        if key.startswith(("TELEGRAM_SESSION_", "TELEGRAM_STORED_ACCOUNTS")):
            monkeypatch.delenv(key)
    payload = json.loads(demo_profile())
    monkeypatch.setenv("TELEGRAM_API_ID", str(payload["apiId"]))
    monkeypatch.setenv("TELEGRAM_API_HASH", payload["apiHash"])
    monkeypatch.setenv("TELEGRAM_SESSION_STRING_WORK", payload["sessionString"])
    state = session_store.State.discover()
    stored = {}
    verified = []

    def read(_state, label):
        if label not in stored:
            raise session_store.ProfileMissing("missing")
        return stored[label]

    def create(_state, label, profile):
        assert label not in stored
        stored[label] = profile

    async def verify(session: StringSession, api_id, api_hash):
        assert api_id == payload["apiId"]
        assert api_hash == payload["apiHash"]
        verified.append(session.save())
        return payload["userId"]

    monkeypatch.setattr(entrypoint, "read_profile", read)
    monkeypatch.setattr(migrate, "read_profile", read)
    monkeypatch.setattr(migrate, "create_profile", create)
    monkeypatch.setattr(migrate, "verify_authorization", verify)
    assert await entrypoint.migrate_inherited(state) == ("work",)
    assert await entrypoint.migrate_inherited(state) == ("work",)
    assert list(stored) == ["work"]
    assert verified == [payload["sessionString"]]
