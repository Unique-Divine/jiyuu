import pytest
from telethon import errors, functions

from telegram_mcp import runner
from telegram_mcp.session_store import LoginRequired, TelegramUnavailable


class _FakeClient:
    def __init__(self, error: Exception | None = None):
        self.error = error
        self.connected = False
        self.started = False

    async def connect(self):
        self.connected = True

    async def __call__(self, request):
        assert isinstance(request, functions.updates.GetStateRequest)
        if self.error is not None:
            raise self.error

    async def start(self):
        self.started = True


@pytest.mark.asyncio
async def test_connect_authorized_client_uses_existing_session_without_interactive_start():
    client = _FakeClient()

    await runner._connect_authorized_client("default", client)

    assert client.connected is True
    assert client.started is False


@pytest.mark.asyncio
async def test_connect_authorized_client_rejects_unauthorized_session():
    client = _FakeClient(errors.AuthKeyUnregisteredError(None))

    with pytest.raises(LoginRequired, match="'default' was revoked or has expired"):
        await runner._connect_authorized_client("default", client)

    assert client.connected is True
    assert client.started is False


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("error", "seconds", "message"),
    [
        (errors.FloodWaitError(None, capture=90), 90, "wait of 90 seconds"),
        (errors.ServerError(None, "RPC_CALL_FAIL", 500), 0, "Telegram is unavailable"),
        (ValueError("Request was unsuccessful 6 time(s)"), 0, "Telegram is unavailable"),
    ],
)
async def test_other_errors_do_not_report_the_login_as_revoked(error, seconds, message):
    with pytest.raises(TelegramUnavailable, match=message) as raised:
        await runner._connect_authorized_client("default", _FakeClient(error))
    assert raised.value.seconds == seconds
