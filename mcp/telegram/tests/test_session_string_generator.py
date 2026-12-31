import asyncio
from datetime import datetime, timedelta, timezone

import pytest

import session_string_generator
from telegram_mcp.session_store import ProfileMissing, StoreError


class _NS:
    def __init__(self, expires):
        self.expires = expires


class _FakeQR:
    def __init__(self, wait_outcomes):
        # Each entry is either an exception to raise on wait(), or None to succeed.
        self._wait_outcomes = list(wait_outcomes)
        self.url = "tg://login?token=fake"
        self.expires = datetime.now(timezone.utc) + timedelta(seconds=30)
        self.recreate_calls = 0

    async def wait(self, timeout=None):
        outcome = self._wait_outcomes.pop(0)
        if outcome is not None:
            raise outcome
        return None

    async def recreate(self):
        self.recreate_calls += 1
        self.expires = datetime.now(timezone.utc) + timedelta(seconds=30)
        return None


class _FakeClient:
    def __init__(self, qr):
        self._qr = qr
        self.disconnected = False
        self.sign_in_calls = []

    async def qr_login(self):
        return self._qr

    async def sign_in(self, phone=None, code=None, *, password=None):
        self.sign_in_calls.append(password)

    async def disconnect(self):
        self.disconnected = True


def test_seconds_until_expiry_handles_naive_and_aware():
    naive = datetime(2999, 1, 1)
    aware = datetime.now(timezone.utc) + timedelta(seconds=30)

    assert session_string_generator._seconds_until_expiry(_NS(naive)) > 1.0
    assert session_string_generator._seconds_until_expiry(_NS(aware)) > 1.0


def test_seconds_until_expiry_never_below_one():
    past = datetime.now(timezone.utc) - timedelta(seconds=10)

    assert session_string_generator._seconds_until_expiry(_NS(past)) == 1.0


def test_qr_login_returns_on_first_successful_scan():
    qr = _FakeQR([None])
    client = _FakeClient(qr)

    asyncio.run(session_string_generator._qr_login(client))

    assert qr.recreate_calls == 0
    assert client.disconnected is False


def test_qr_login_refreshes_after_expiry_then_succeeds():
    qr = _FakeQR([asyncio.TimeoutError(), None])
    client = _FakeClient(qr)

    asyncio.run(session_string_generator._qr_login(client))

    assert qr.recreate_calls == 1
    assert client.disconnected is False


def test_qr_login_gives_up_after_max_refreshes(monkeypatch):
    monkeypatch.setattr(session_string_generator, "_QR_MAX_REFRESHES", 3)
    qr = _FakeQR([asyncio.TimeoutError()] * 3)
    client = _FakeClient(qr)

    with pytest.raises(SystemExit):
        asyncio.run(session_string_generator._qr_login(client))

    assert qr.recreate_calls == 3
    assert client.disconnected is True


def test_qr_login_uses_hidden_password_prompt_for_2fa(monkeypatch):
    qr = _FakeQR([session_string_generator.errors.SessionPasswordNeededError(request=None)])
    client = _FakeClient(qr)
    prompted = []

    monkeypatch.setattr("getpass.getpass", lambda prompt: prompted.append(prompt) or "secret")

    asyncio.run(session_string_generator._qr_login(client))

    assert prompted == ["\nTwo-factor authentication enabled. Please enter your password: "]
    assert client.sign_in_calls == ["secret"]


def test_phone_login_uses_hidden_password_prompt_for_2fa(monkeypatch):
    class _Client:
        def __init__(self):
            self.sign_in_calls = []

        async def send_code_request(self, phone):
            self.phone = phone

        async def disconnect(self):
            return None

        async def sign_in(self, *args, **kwargs):
            if kwargs.get("password") is not None:
                self.sign_in_calls.append(kwargs["password"])
                return None
            raise session_string_generator.errors.SessionPasswordNeededError(request=None)

    client = _Client()
    prompted = []
    entered = iter(["+10000000000"])

    monkeypatch.setattr("builtins.input", lambda _prompt="": next(entered))
    monkeypatch.setattr("getpass.getpass", lambda prompt: prompted.append(prompt) or "secret")

    asyncio.run(session_string_generator._phone_login(client))

    assert client.phone == "+10000000000"
    assert prompted == [
        "Verification code: ",
        "Two-factor authentication enabled. Please enter your password: ",
    ]
    assert client.sign_in_calls == ["secret"]


def test_parse_args_qr_selects_qr_login(monkeypatch):
    monkeypatch.setattr("sys.argv", ["session_string_generator.py", "--qr"])

    args = session_string_generator._parse_args()

    assert args.qr is True
    assert args.phone is False


def test_parse_args_phone_selects_phone_login(monkeypatch):
    monkeypatch.setattr("sys.argv", ["session_string_generator.py", "--phone"])

    args = session_string_generator._parse_args()

    assert args.qr is False
    assert args.phone is True


def test_parse_args_without_flags_keeps_interactive_login_choice(monkeypatch):
    monkeypatch.setattr("sys.argv", ["session_string_generator.py"])

    args = session_string_generator._parse_args()

    assert args.qr is False
    assert args.phone is False


def test_parse_args_rejects_conflicting_login_modes(monkeypatch):
    monkeypatch.setattr("sys.argv", ["session_string_generator.py", "--qr", "--phone"])

    with pytest.raises(SystemExit):
        session_string_generator._parse_args()


@pytest.fixture(autouse=True)
def no_saved_profile(monkeypatch):
    def missing(_state, _name):
        raise ProfileMissing("missing")

    monkeypatch.setattr(session_string_generator, "read_profile", missing)


def test_login_checks_the_encrypted_store_before_asking_for_anything(monkeypatch, tmp_path):
    def broken(_state, _name):
        raise StoreError("encrypt-secrets is not available")

    monkeypatch.setattr("sys.stdin.isatty", lambda: True)
    monkeypatch.setattr("sys.stderr.isatty", lambda: True)
    monkeypatch.setattr("builtins.input", lambda _prompt="": pytest.fail("asked too early"))
    monkeypatch.setattr(session_string_generator, "_check_installation", lambda: None)

    monkeypatch.setattr(session_string_generator, "read_profile", broken)
    with pytest.raises(SystemExit, match="encrypt-secrets is not available"):
        asyncio.run(session_string_generator.enroll(["--qr"]))

    (tmp_path / "telegram-mcp").mkdir()
    (tmp_path / "telegram-mcp" / "secrets").mkdir(mode=0o755)
    monkeypatch.setenv("BOKU_HOME", str(tmp_path))
    with pytest.raises(SystemExit, match="must be private"):
        asyncio.run(session_string_generator.enroll(["--qr"]))


def test_main_disconnects_when_authentication_fails(monkeypatch):
    disconnected = []

    class Client:
        def __init__(self, *args, **kwargs):
            pass

        async def connect(self):
            raise RuntimeError("synthetic connect failure")

        async def disconnect(self):
            disconnected.append(True)

    monkeypatch.setattr("sys.argv", ["session_string_generator.py", "--qr"])
    monkeypatch.setattr("builtins.input", lambda prompt="": "123")
    monkeypatch.setattr("getpass.getpass", lambda prompt: "a" * 32)
    monkeypatch.setattr("sys.stdin.isatty", lambda: True)
    monkeypatch.setattr("sys.stderr.isatty", lambda: True)
    monkeypatch.setattr(session_string_generator, "TelegramClient", Client)
    monkeypatch.setattr(session_string_generator, "_check_installation", lambda: None)
    with pytest.raises(SystemExit):
        session_string_generator.main()
    assert disconnected == [True]


def test_setup_saves_the_session_without_printing_it(monkeypatch, capsys, tmp_path):
    from types import SimpleNamespace

    from telethon.crypto import AuthKey

    from telegram_mcp.session_store import Profile

    saved: list[Profile] = []

    class Client:
        def __init__(self, session, *args, **kwargs):
            session.set_dc(2, "192.0.2.1", 443)
            session.auth_key = AuthKey(b"a" * 256)

        async def connect(self):
            pass

        async def disconnect(self):
            pass

        async def is_user_authorized(self):
            return True

        async def get_me(self):
            return SimpleNamespace(id=123, bot=False)

    async def save(state, name, profile):
        assert state.tool.parent == tmp_path
        assert name == "default"
        saved.append(profile)

    monkeypatch.setenv("BOKU_HOME", str(tmp_path))
    monkeypatch.setattr("sys.argv", ["session_string_generator.py", "--qr"])
    monkeypatch.setattr("sys.stdin.isatty", lambda: True)
    monkeypatch.setattr("sys.stderr.isatty", lambda: True)
    monkeypatch.setattr("builtins.input", lambda prompt="": "123")
    monkeypatch.setattr("getpass.getpass", lambda prompt: "a" * 32)
    monkeypatch.setattr(session_string_generator, "_check_installation", lambda: None)
    monkeypatch.setattr(session_string_generator, "TelegramClient", Client)
    monkeypatch.setattr(session_string_generator, "import_profile", save)

    assert asyncio.run(session_string_generator.enroll()) == "default"

    (profile,) = saved
    assert profile.user_id == 123
    output = capsys.readouterr()
    assert profile.session_string not in output.out + output.err
    assert profile.api_hash not in output.out + output.err
