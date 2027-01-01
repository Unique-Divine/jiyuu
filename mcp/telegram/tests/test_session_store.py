import json
import os
import stat
from types import SimpleNamespace

import pytest
from telethon.crypto.authkey import AuthKey
from telethon.sessions import StringSession

from telegram_mcp import entrypoint, session_store as store


def demo_profile(user_id=42):
    session = StringSession()
    session.set_dc(2, "192.0.2.25", 443)
    session.auth_key = AuthKey(b"f" * 256)
    return json.dumps(
        {"apiId": 123, "apiHash": "a" * 32, "sessionString": session.save(), "userId": user_id}
    ).encode()


def test_private_state_and_duplicate_authorization_lock(monkeypatch, tmp_path):
    monkeypatch.setenv("BOKU_HOME", os.fspath(tmp_path / "boku"))
    state = store.State.discover()
    for path in [state.tool, state.tool / "secrets", state.tool / "logs", state.socket.parent]:
        assert stat.S_IMODE(path.stat().st_mode) == 0o700
    profile = store.Profile.parse(demo_profile())
    with store.lock_authorization(state, profile.session()):
        with pytest.raises(store.StoreError, match="already in use"):
            with store.lock_authorization(state, profile.session()):
                pytest.fail("authorization used twice")
    with store.lock_authorization(state, profile.session()):
        pass


@pytest.mark.asyncio
async def test_doctor_reports_a_login_in_use(monkeypatch, tmp_path, capsys):
    monkeypatch.setenv("BOKU_HOME", os.fspath(tmp_path / "boku"))
    monkeypatch.delenv("TELEGRAM_STORED_ACCOUNTS", raising=False)
    profile = store.Profile.parse(demo_profile())
    monkeypatch.setattr(entrypoint, "resolve_helper", lambda *_, **__: None)
    monkeypatch.setattr(entrypoint, "read_profile", lambda *_: profile)
    with store.lock_authorization(store.State.discover(), profile.session()):
        assert await entrypoint.doctor() == 0
    assert "Encrypted Telegram profile 'default' is in use." in capsys.readouterr().out


def test_state_accepts_legacy_readable_parents_but_requires_private_children(
    monkeypatch, tmp_path
):
    base = tmp_path / "boku"
    tool = base / "telegram-mcp"
    tool.mkdir(parents=True)
    for path in (base, tool):
        path.chmod(0o755)
    monkeypatch.setenv("BOKU_HOME", str(base))
    state = store.State.discover()
    with store.lock_authorization(state, store.Profile.parse(demo_profile()).session()):
        assert stat.S_IMODE(state.socket.parent.stat().st_mode) == 0o700

    (tool / "secrets").chmod(0o755)
    with pytest.raises(store.StoreError, match="must be private"):
        store.State.discover()
    (tool / "secrets").chmod(0o700)
    base.chmod(0o775)
    with pytest.raises(store.StoreError, match="writable only by its owner"):
        store.State.discover()


def test_stored_profile_accepts_custody_and_refuses_bots_and_bad_payloads():
    custody = store.Profile.parse(demo_profile(store.CUSTODY_ID))
    store.validate_identity(SimpleNamespace(id=custody.user_id, bot=False), store.CUSTODY_ID)
    with pytest.raises(store.StoreError, match="Invalid encrypted"):
        store.Profile.parse(b"bad secret")
    for entry in [SimpleNamespace(id=12, bot=False), SimpleNamespace(id=42, bot=True), None]:
        with pytest.raises(store.StoreError, match="approved human"):
            store.validate_identity(entry, 42)


def test_helper_uses_pipes_and_discards_its_diagnostics(monkeypatch, tmp_path):
    monkeypatch.setenv("BOKU_HOME", os.fspath(tmp_path / "boku"))
    state = store.State.discover()
    seen = []

    def helper(arguments, **options):
        seen.append((arguments, options))
        return SimpleNamespace(stdout=demo_profile(), stderr=b"", returncode=0)

    monkeypatch.setattr(store.shutil, "which", lambda _: "/private/encrypt-secrets")
    monkeypatch.setattr(store.subprocess, "run", helper)
    account = store.read_profile(state, "test")
    assert account.user_id == 42
    store._helper(state, "put", "test", demo_profile())
    assert seen[0][0] == [
        "/private/encrypt-secrets",
        "--store",
        str(state.tool / "secrets"),
        "get",
        "telegram-test",
    ]
    assert seen[1][1]["input"] == demo_profile()
    assert seen[1][1]["env"] == {}
    assert "sessionString" not in " ".join(seen[1][0])
    monkeypatch.setattr(
        store.subprocess,
        "run",
        lambda *_args, **_kwargs: SimpleNamespace(stdout=b"", stderr=demo_profile(), returncode=1),
    )
    with pytest.raises(store.StoreError, match="^Encrypted profile operation failed$"):
        store.read_profile(state, "test")


@pytest.mark.asyncio
async def test_import_only_stores_live_verified_account(monkeypatch, tmp_path):
    monkeypatch.setenv("BOKU_HOME", os.fspath(tmp_path / "boku"))
    state = store.State.discover()
    profile = store.Profile.parse(demo_profile())
    events = []
    user = SimpleNamespace(id=99, bot=False)

    class Client:
        def __init__(self, session, api_id, api_hash, **kwargs):
            assert api_id == 123
            assert kwargs["request_retries"] == kwargs["flood_sleep_threshold"] == 0

        async def connect(self):
            events.append("connect")

        async def get_me(self):
            return user

        async def disconnect(self):
            events.append("disconnect")

    def missing_profile(*_args):
        raise store.ProfileMissing("missing")

    monkeypatch.setattr(store, "read_profile", missing_profile)
    monkeypatch.setattr(store, "TelegramClient", Client)
    monkeypatch.setattr(store, "_helper", lambda *_: events.append("put"))
    with pytest.raises(store.StoreError, match="does not match"):
        await store.import_profile(state, "test", profile)
    assert events == ["connect", "disconnect"]
    user.id = 42
    await store.import_profile(state, "test", profile)
    assert events[2:] == ["connect", "disconnect", "put"]


@pytest.mark.asyncio
async def test_import_keeps_existing_profile_for_a_different_user(monkeypatch, tmp_path):
    monkeypatch.setenv("BOKU_HOME", os.fspath(tmp_path / "boku"))
    state = store.State.discover()
    existing = store.Profile.parse(demo_profile())
    events = []
    monkeypatch.setattr(store, "read_profile", lambda *_args: existing)
    monkeypatch.setattr(store, "verify_authorization", lambda *_args: events.append("verify"))
    monkeypatch.setattr(store, "write_profile", lambda *_args: events.append("write"))
    with pytest.raises(store.StoreError, match="different Telegram user"):
        await store.import_profile(state, "default", store.Profile.parse(demo_profile(99)))
    assert events == []


def test_missing_helper_downloads_verified_asset_and_reuses_it_offline(monkeypatch, tmp_path):
    from hashlib import sha256
    from io import BytesIO

    binary = b"fixture executable"
    manifest = {
        "version": "0.1.0",
        "assets": {"linux-x64": {"size": len(binary), "sha256": sha256(binary).hexdigest()}},
    }
    path = tmp_path / "session_store.py"
    path.with_name("encrypt-secrets-version.json").write_text(json.dumps(manifest))
    monkeypatch.setattr(store, "__file__", str(path))
    monkeypatch.setattr(store.shutil, "which", lambda _: None)
    monkeypatch.setattr(store.platform, "system", lambda: "Linux")
    monkeypatch.setattr(store.platform, "machine", lambda: "x86_64")
    state = store.State(tmp_path / "telegram-mcp")
    requests = []

    class Response(BytesIO):
        def geturl(self):
            return "https://example.com/verified-fixture"

    def request(url, timeout):
        requests.append(url)
        return Response(binary)

    monkeypatch.setattr(store, "urlopen", request)
    downloaded = store.resolve_helper(state)
    assert downloaded.read_bytes() == binary
    assert stat.S_IMODE(downloaded.stat().st_mode) == 0o700
    assert requests == [
        "https://github.com/Unique-Divine/jiyuu/releases/download/"
        "encrypt-secrets/v0.1.0/encrypt-secrets-linux-x64.bin"
    ]

    def offline(*args, **kwargs):
        raise OSError("private transport message")

    monkeypatch.setattr(store, "urlopen", offline)
    assert store.resolve_helper(state) == downloaded
    downloaded.write_bytes(b"corrupt")
    with pytest.raises(store.StoreError, match="Could not download or cache encrypt-secrets"):
        store.resolve_helper(state)
    assert downloaded.read_bytes() == b"corrupt"

    monkeypatch.setattr(store, "urlopen", lambda *a, **k: Response(b"x" * len(binary)))
    with pytest.raises(store.StoreError, match="checksum"):
        store.resolve_helper(state)
    assert downloaded.read_bytes() == b"corrupt"
