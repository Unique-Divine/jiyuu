"""Connection ownership, tested with real Telethon against a local fake server."""

import asyncio
import contextlib
import inspect
import json
import time

import pytest
import pytest_asyncio
from telethon import TelegramClient, errors, events as telethon_events, functions, types
from telethon.network import MTProtoSender

from fake_telegram import USER_ID, FakeTelegram
from telegram_mcp import connection, fill as fill_module, runner, runtime, server_info
from telegram_mcp.connection import (
    ConnectionLost,
    ConnectionOwner,
    LoginRevoked,
    OutcomeUnknown,
    TelegramOffline,
    WrongAccount,
)
from telegram_mcp.fill import Action, PoolTransport
from telegram_mcp.tools import accounts, events

READ = functions.help.GetNearestDcRequest


def message():
    return functions.messages.SendMessageRequest(types.InputPeerSelf(), "hi", random_id=1)


@pytest.fixture(autouse=True)
def short_times(monkeypatch):
    monkeypatch.setattr(connection, "CALL_WAIT_SECONDS", 1.5)
    monkeypatch.setattr(connection, "CHECK_TIMEOUT_SECONDS", 0.3)
    monkeypatch.setattr(connection, "RETRY_SECONDS", 0.1)
    monkeypatch.setattr(connection, "MAX_RETRY_SECONDS", 0.4)


@pytest_asyncio.fixture
async def telegram():
    server = FakeTelegram()
    await server.start()
    yield server
    await server.stop()


@contextlib.asynccontextmanager
async def connected(server, label="main", verify=None):
    client = server.client()
    client.owner = ConnectionOwner(client, label, verify)
    client.owner.start()
    try:
        yield client
    finally:
        await client.owner.stop()


async def until(condition, seconds=3.0):
    deadline = time.monotonic() + seconds
    while not condition():
        assert time.monotonic() < deadline, "the expected state never came"
        await asyncio.sleep(0.01)


async def break_connection(server, client):
    """Drop the connection, and wait until the client has noticed."""
    server.drop()
    link = client.owner._link
    await until(link.lost.done)


# Simultaneous calls


@pytest.mark.asyncio
@pytest.mark.parametrize("calls", [1, 2, 3, 50])
async def test_simultaneous_calls_on_a_dead_connection_share_one_reconnect(telegram, calls):
    async with connected(telegram) as client:
        await client(READ())
        before = telegram.connections
        await break_connection(telegram, client)

        async def tool(index):
            # A chat's parallel tool calls arrive a few milliseconds apart, so
            # later ones find the first one's connection half open.
            await asyncio.sleep(min(index * 0.01, 0.1))
            await runtime.ensure_connected(client)
            return await client(READ())

        answers = await asyncio.gather(*(tool(index) for index in range(calls)))

        assert len(answers) == calls
        assert telegram.connections == before + 1
        assert client.owner.state == "ready"


@pytest.mark.asyncio
async def test_old_connection_that_closes_slowly_cannot_break_the_new_one(telegram):
    async with connected(telegram) as client:
        await client(READ())
        # Telegram stops reading, so the client's send buffer can never drain.
        telegram.writers[-1].transport.pause_reading()
        client._sender._connection._writer.write(b"x" * 30_000_000)
        client.owner._link.answered_at = 0

        await asyncio.gather(*(client(READ()) for _ in range(3)))
        # Longer than the three seconds the old code waited for a close.
        await asyncio.sleep(3.5)
        connections = telegram.connections
        await client(READ())

        assert telegram.connections == connections == 2


@pytest.mark.asyncio
async def test_connection_that_went_silent_during_sleep_is_checked_once(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"*"}
        client.owner._link.answered_at -= 3600
        checks = telegram.seen.count("GetStateRequest")

        calls = asyncio.gather(*(client(READ()) for _ in range(20)))
        await until(lambda: telegram.seen.count("GetStateRequest") > checks)
        await asyncio.sleep(0.1)
        assert telegram.seen.count("GetStateRequest") == checks + 1
        telegram.silent = set()

        assert len(await calls) == 20


@pytest.mark.asyncio
async def test_answered_requests_prove_the_connection_without_a_check(telegram, monkeypatch):
    monkeypatch.setattr(connection, "PROOF_SECONDS", 0.3)
    async with connected(telegram) as client:
        await client(READ())
        checks = telegram.seen.count("GetStateRequest")
        for _ in range(5):
            await asyncio.sleep(0.1)
            await client(READ())
        assert telegram.seen.count("GetStateRequest") == checks


# Outages


@pytest.mark.asyncio
async def test_outage_fails_calls_in_time_and_recovers_without_a_call(telegram):
    async with connected(telegram) as client:
        await client(READ())
        await telegram.stop()
        await until(lambda: client.owner.state == "offline")
        seen = len(telegram.seen)
        started = time.monotonic()

        results = await asyncio.gather(
            *(client(message()) for _ in range(5)), return_exceptions=True
        )

        assert [type(result) for result in results] == [TelegramOffline] * 5
        assert time.monotonic() - started < 2.5
        assert len(telegram.seen) == seen
        assert client.owner.state == "offline"

        await telegram.start()
        await until(lambda: client.owner.state == "ready")
        await client(READ())


@pytest.mark.asyncio
async def test_a_waiting_call_shortens_a_long_retry_delay(telegram, monkeypatch):
    monkeypatch.setattr(connection, "MAX_RETRY_SECONDS", 60)
    async with connected(telegram) as client:
        await client(READ())
        await telegram.stop()
        await until(lambda: client.owner.state == "offline")
        # By now the owner is far into its backoff.
        await asyncio.sleep(1.0)
        await telegram.start()
        await client(READ())


@pytest.mark.asyncio
async def test_messages_missed_while_offline_arrive_after_a_reconnect(telegram):
    async with connected(telegram) as client:
        await client(READ())
        arrived = []

        async def handler(event):
            # The handler's own requests wait for the owner, like a tool call's.
            connection.leave_owner_context()
            await client(READ())
            arrived.append(event.raw_text)

        client.add_event_handler(handler, telethon_events.NewMessage(incoming=True))
        telegram.missed = ["sent while offline"]
        telegram.drop()
        await until(lambda: arrived == ["sent while offline"])
        assert client.owner.info()["reconnects"] == 1


@pytest.mark.asyncio
async def test_one_offline_account_does_not_affect_another(telegram):
    other = FakeTelegram()
    await other.start()
    async with connected(telegram) as client, connected(other, "other") as offline:
        await asyncio.gather(client(READ()), offline(READ()))
        await other.stop()
        await until(lambda: offline.owner.state == "offline")

        results = await asyncio.gather(client(READ()), offline(READ()), return_exceptions=True)

        assert isinstance(results[0], types.NearestDc)
        assert isinstance(results[1], TelegramOffline)


# Requests in flight


@pytest.mark.asyncio
async def test_a_message_whose_connection_drops_is_sent_once_and_reported_unknown(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"SendMessageRequest"}
        sending = asyncio.create_task(client(message()))
        await until(lambda: "SendMessageRequest" in telegram.seen)
        telegram.silent = set()
        telegram.drop()

        with pytest.raises(OutcomeUnknown, match="may have gone through"):
            await sending
        await until(lambda: client.owner.state == "ready")
        await client(READ())
        assert telegram.seen.count("SendMessageRequest") == 1


@pytest.mark.asyncio
async def test_a_read_whose_connection_drops_is_not_repeated(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"GetNearestDcRequest"}
        before = telegram.seen.count("GetNearestDcRequest")
        reading = asyncio.create_task(client(READ()))
        await until(lambda: telegram.seen.count("GetNearestDcRequest") > before)
        telegram.drop()

        with pytest.raises(ConnectionLost, match="safe to try again"):
            await reading
        assert telegram.seen.count("GetNearestDcRequest") == before + 1


@pytest.mark.asyncio
async def test_cancelling_one_call_leaves_the_others_alone(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"GetNearestDcRequest"}
        cancelled = asyncio.create_task(client(READ()))
        await asyncio.sleep(0.05)
        telegram.silent = set()
        neighbor = asyncio.create_task(client(READ()))
        cancelled.cancel()

        assert isinstance(await neighbor, types.NearestDc)
        with pytest.raises(asyncio.CancelledError):
            await cancelled
        assert telegram.connections == 1


@pytest.mark.asyncio
async def test_cancelling_a_call_that_waits_does_not_stop_the_reconnect(telegram):
    async with connected(telegram) as client:
        await client(READ())
        await telegram.stop()
        await until(lambda: client.owner.state == "offline")
        first, second = (asyncio.create_task(client(READ())) for _ in range(2))
        await asyncio.sleep(0.2)
        first.cancel()
        await telegram.start()
        assert isinstance(await second, types.NearestDc)
        assert client.owner._waiting == 0


@pytest.mark.asyncio
async def test_a_refusal_from_telegram_reaches_the_caller_and_keeps_the_connection(telegram):
    telegram.errors["SendMessageRequest"] = (400, "PEER_ID_INVALID")
    async with connected(telegram) as client:
        with pytest.raises(errors.PeerIdInvalidError):
            await client(message())
        await client(READ())
        assert telegram.connections == 1


@pytest.mark.asyncio
async def test_a_download_on_a_replaced_connection_says_so(telegram):
    async with connected(telegram) as client:
        await client(READ())
        old = client._sender
        telegram.drop()
        await until(lambda: client._sender is not old)
        with pytest.raises(ConnectionLost, match="during a transfer"):
            await client._call(old, READ())


# Login


@pytest.mark.asyncio
async def test_revoked_login_fails_at_once_and_stops_connecting(telegram):
    telegram.errors["GetStateRequest"] = (401, "AUTH_KEY_UNREGISTERED")
    async with connected(telegram) as client:
        with pytest.raises(LoginRevoked, match="Log in again"):
            await client(READ())
        connections = telegram.connections
        started = time.monotonic()
        with pytest.raises(LoginRevoked):
            await client(READ())
        assert time.monotonic() - started < 0.1
        await asyncio.sleep(0.6)
        assert telegram.connections == connections == 1


@pytest.mark.asyncio
async def test_login_revoked_during_a_call_is_confirmed_by_the_owner(telegram):
    async with connected(telegram) as client:
        await client(READ())
        for name in ("GetNearestDcRequest", "GetStateRequest"):
            telegram.errors[name] = (401, "SESSION_REVOKED")
        with pytest.raises(errors.SessionRevokedError):
            await client(READ())
        await until(lambda: client.owner.state == "revoked")


@pytest.mark.asyncio
async def test_a_flood_wait_on_the_login_check_proves_the_connection(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.errors["GetStateRequest"] = (420, "FLOOD_WAIT_30")
        await break_connection(telegram, client)
        await client(READ())
        assert client.owner.state == "ready"


@pytest.mark.asyncio
async def test_a_server_error_is_not_a_revoked_login(telegram, monkeypatch):
    monkeypatch.setattr(connection, "CONNECT_TIMEOUT_SECONDS", 0.5)
    telegram.errors["GetStateRequest"] = (500, "INTERDC_2_CALL_ERROR")
    async with connected(telegram) as client:
        await asyncio.sleep(0.8)
        assert client.owner.state != "revoked"
        telegram.errors.clear()
        await client(READ())


@pytest.mark.asyncio
async def test_a_forgotten_key_is_final_only_after_several_replies(telegram):
    telegram.transport_error = 404
    async with connected(telegram) as client:
        await until(lambda: client.owner.state == "revoked")
        assert telegram.connections == connection.MAX_KEY_NOT_FOUND

    telegram.connections = 0
    async with connected(telegram) as client:
        await until(lambda: telegram.connections == 1)
        telegram.transport_error = None
        await client(READ())


@pytest.mark.asyncio
async def test_no_call_runs_on_the_wrong_account(telegram):
    async def verify(client):
        assert (await client.get_me()).id == USER_ID
        raise WrongAccount("not the approved profile")

    async with connected(telegram, verify=verify) as client:
        with pytest.raises(LoginRevoked, match="not the approved profile"):
            await client(READ())
    assert "GetNearestDcRequest" not in telegram.seen


@pytest.mark.asyncio
async def test_a_data_center_move_keeps_the_saved_key(telegram):
    telegram.errors["GetNearestDcRequest"] = (303, "USER_MIGRATE_4")
    async with connected(telegram) as client:
        with pytest.raises(TelegramOffline, match="data center 4"):
            await client(READ())
        assert client.session.auth_key is not None


# The rest of the server


@pytest.mark.asyncio
async def test_message_handlers_wait_for_the_connection_like_tool_calls(telegram):
    async with connected(telegram) as client:
        await client(READ())
        seen = []

        async def handler():
            connection.leave_owner_context()
            seen.append(client.owner.acts_for_current_task())

        async def update_loop():
            seen.append(client.owner.acts_for_current_task())
            await asyncio.create_task(handler())

        await client.owner._as_owner(update_loop())
        assert seen == [True, False]
        assert "leave_owner_context()" in inspect.getsource(events._on_new_incoming)


@pytest.mark.asyncio
async def test_tools_report_connection_failures(telegram, monkeypatch):
    async with connected(telegram) as client:
        await client(READ())
        await telegram.stop()
        await until(lambda: client.owner.state == "offline")
        monkeypatch.setitem(runtime.clients, "main", client)

        with pytest.raises(TelegramOffline) as caught:
            await runtime.resolve_entity(1, client)
        result = json.loads(runtime.log_and_format_error("get_chat", caught.value))
        assert result["error"]["type"] == "offline"
        assert result["error"]["sent"] == "no"

        assert "main: (Telegram is offline" in await accounts.list_accounts()
        waited = json.loads(await events.wait_for_new_message(timeout=0.01))
        assert waited["reason"] == "offline"
        assert waited["offline_accounts"] == ["main"]

        info = server_info.account_info("main", client, {})["connection"]
        assert info["state"] == "offline"
        assert info["lastAnswer"] and info["lastError"]


@pytest.mark.asyncio
async def test_shutdown_is_quick_and_answers_running_calls(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"SendMessageRequest"}
        sending = asyncio.create_task(client(message()))
        await until(lambda: "SendMessageRequest" in telegram.seen)
        started = time.monotonic()
        await client.owner.stop()

        assert time.monotonic() - started < 0.5
        with pytest.raises(OutcomeUnknown):
            await sending
        with pytest.raises(TelegramOffline):
            await client(READ())


@pytest.mark.asyncio
async def test_stdio_startup_fails_clearly_when_telegram_cannot_be_used(telegram, monkeypatch):
    monkeypatch.setattr(runner, "STARTUP_WAIT_SECONDS", 0.5)
    client = telegram.client()
    telegram.errors["GetStateRequest"] = (401, "AUTH_KEY_UNREGISTERED")
    runner._start_owner("main", client)
    with pytest.raises(RuntimeError, match="Interactive phone login is disabled"):
        await runner._require_connection("main", client)
    await client.owner.stop()

    telegram.errors.clear()
    await telegram.stop()
    client = telegram.client()
    runner._start_owner("main", client)
    with pytest.raises(TelegramOffline):
        await runner._require_connection("main", client)
    await client.owner.stop()


@pytest.mark.parametrize(
    "request_type, safe",
    [
        (functions.messages.GetHistoryRequest, True),
        (functions.contacts.ResolveUsernameRequest, True),
        (functions.upload.SaveFilePartRequest, True),
        (functions.upload.SaveBigFilePartRequest, True),
        (functions.messages.SendMessageRequest, False),
        (functions.messages.GetBotCallbackAnswerRequest, False),
        (functions.messages.SaveDraftRequest, False),
        (functions.channels.InviteToChannelRequest, False),
    ],
)
def test_only_known_reads_are_called_safe_to_repeat(request_type, safe):
    request = request_type.__new__(request_type)
    assert connection.is_safe_to_repeat(request) is safe
    assert connection.is_safe_to_repeat([request, request]) is safe


def test_telethon_still_has_the_private_attributes_that_connection_uses():
    client = FakeTelegram().client()
    for name in (
        "_sender",
        "_log",
        "_timeout",
        "_updates_queue",
        "_updates_handle",
        "_keepalive_handle",
        "_auth_key_callback",
        "_switch_dc",
    ):
        assert hasattr(client, name), name
    assert list(inspect.signature(TelegramClient._call).parameters) == [
        "self",
        "sender",
        "request",
        "ordered",
        "flood_sleep_threshold",
    ]
    assert {
        "auth_key",
        "loggers",
        "retries",
        "delay",
        "auto_reconnect",
        "connect_timeout",
        "auth_key_callback",
        "updates_queue",
    } <= set(inspect.signature(MTProtoSender.__init__).parameters)
    assert hasattr(client._sender, "_connection")


@pytest.mark.asyncio
async def test_a_fill_that_cannot_reach_telegram_is_retried(telegram, monkeypatch, tmp_path):
    from test_broker_fill import create_request, fixture_state

    async with connected(telegram) as client:
        await client(READ())
        transport = PoolTransport(client, fixture_state(monkeypatch, tmp_path), str(USER_ID), b"")
        await transport.snapshot()
        identity = transport.identity

        async def then_go_offline():
            result = await identity()
            await telegram.stop()
            await until(lambda: client.owner.state == "offline")
            return result

        monkeypatch.setattr(transport, "identity", then_go_offline)
        action = Action.parse(create_request() | {"accountId": str(USER_ID)})

        assert (await transport.execute_locked(action))["outcome"] == "retry"
        assert "CreateChannelRequest" not in telegram.seen
        # Nothing was recorded, so the same action may run once Telegram is back.
        assert transport.journal.guard(action, fill_module.now_ms(), reserve=True) is None
