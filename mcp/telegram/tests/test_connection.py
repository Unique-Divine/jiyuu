"""Connection ownership, tested with real Telethon against a local fake server."""

import asyncio
import contextlib
from functools import partial
import inspect
import io
import json
import time
from types import SimpleNamespace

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
from telegram_mcp.session_store import LoginRequired, Profile, State, StoreError
from telegram_mcp.tools import accounts, events, groups, profile

READ = functions.help.GetNearestDcRequest


def message():
    return functions.messages.SendMessageRequest(types.InputPeerSelf(), "hi", random_id=1)


@pytest.fixture(autouse=True)
def short_times(monkeypatch):
    monkeypatch.setattr(connection, "CALL_WAIT_SECONDS", 1.5)
    monkeypatch.setattr(connection, "CHECK_TIMEOUT_SECONDS", 0.3)
    monkeypatch.setattr(connection, "RETRY_SECONDS", 0.1)
    monkeypatch.setattr(connection, "MAX_RETRY_SECONDS", 0.4)
    monkeypatch.setattr(connection, "SLOW_ANSWER_SECONDS", 0.5)
    monkeypatch.setattr(connection, "STABLE_SECONDS", 0.0)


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
async def test_a_download_continues_on_the_new_connection(telegram):
    async with connected(telegram) as client:
        await client(READ())
        location = types.InputDocumentFileLocation(1, 1, b"", "")
        received = b""
        async for chunk in client.iter_download(location, request_size=4096):
            if not received:
                await break_connection(telegram, client)
            received += chunk
        assert received == telegram.file
        assert telegram.connections == 2


# Login


@pytest.mark.asyncio
async def test_revoked_login_fails_at_once_and_stops_connecting(telegram):
    telegram.errors["GetStateRequest"] = (401, "AUTH_KEY_UNREGISTERED")
    async with connected(telegram) as client:
        with pytest.raises(LoginRevoked, match="revoked or has expired.*login --profile main$"):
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
async def test_a_server_error_on_the_check_keeps_the_connection(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"SendMessageRequest"}
        sending = asyncio.create_task(client(message()))
        await until(lambda: "SendMessageRequest" in telegram.seen)
        telegram.errors["GetStateRequest"] = (500, "INTERNAL")
        client.owner._link.answered_at = 0
        await client(READ())
        assert not sending.done()
        assert telegram.connections == 1
        sending.cancel()


@pytest.mark.asyncio
async def test_a_past_flood_wait_does_not_prove_a_dead_connection(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.errors["GetStateRequest"] = (420, "FLOOD_WAIT_300")
        for _ in range(2):
            client.owner._doubt((await client.owner.ready()))
            await client(READ())
        telegram.silent = {"*"}
        client.owner._link.answered_at = 0
        with pytest.raises(TelegramOffline):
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
async def test_message_handlers_wait_for_the_connection_like_tool_calls(telegram, monkeypatch):
    async with connected(telegram) as client:
        await client(READ())
        seen = {}

        async def without_leaving(event):
            seen["plain handler"] = client.owner.acts_for_current_task()

        def record(*_):
            seen["incoming handler"] = client.owner.acts_for_current_task()

        monkeypatch.setattr(events, "record", record)
        for handler in (without_leaving, partial(events._on_new_incoming, "main")):
            client.add_event_handler(handler, telethon_events.NewMessage(incoming=True))
        telegram.missed = ["hello"]
        telegram.drop()
        await until(lambda: len(seen) == 2)
        assert seen == {"plain handler": True, "incoming handler": False}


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

        assert "main (current): (Telegram is offline" in await accounts.list_accounts()
        assert json.loads(events._no_event("main")) == {"event": False, "reason": "offline"}

        info = server_info.account_info("main", client)["connection"]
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
async def test_startup_needs_a_usable_login_but_not_a_connection(telegram, monkeypatch):
    async def start(*user_ids):
        owners = [
            runner._start_owner("main", telegram.client(), Profile(1, "a" * 32, "", user_id))
            for user_id in user_ids
        ]
        try:
            await runner._require_a_usable_login(owners)
        finally:
            states = [owner.state for owner in owners]
            await asyncio.gather(*(owner.stop() for owner in owners))
        return states

    assert await start(USER_ID) == ["ready"]
    # One bad login doesn't take the others down.
    assert await start(USER_ID + 1, USER_ID) == ["revoked", "ready"]
    with pytest.raises(StoreError, match="does not match the approved human profile"):
        await start(USER_ID + 1)
    telegram.errors["GetStateRequest"] = (401, "AUTH_KEY_UNREGISTERED")
    with pytest.raises(LoginRequired, match="login --profile main$"):
        await start(USER_ID, USER_ID)

    await telegram.stop()
    monkeypatch.setattr(runner, "STARTUP_WAIT_SECONDS", 0.3)
    assert (await start(USER_ID))[0] in ("connecting", "offline")


@pytest.mark.asyncio
async def test_a_login_rejected_while_reading_the_profile_is_not_a_wrong_account(telegram):
    telegram.errors["GetUsersRequest"] = (401, "SESSION_REVOKED")
    owner = runner._start_owner("main", telegram.client(), Profile(1, "a" * 32, "", USER_ID))
    try:
        await until(lambda: owner.state == "offline")
        assert owner.refusal is None
        telegram.errors["GetStateRequest"] = (401, "SESSION_REVOKED")
        await until(lambda: owner.state == "revoked")
        assert isinstance(owner.refusal, LoginRequired)
    finally:
        await owner.stop()


@pytest.mark.asyncio
async def test_wait_tools_name_the_login_command_after_a_revocation(telegram, monkeypatch):
    telegram.errors["GetStateRequest"] = (401, "SESSION_REVOKED")
    async with connected(telegram) as client:
        await until(lambda: client.owner.state == "revoked")
        monkeypatch.setitem(runtime.clients, "main", client)
        with pytest.raises(LoginRevoked, match="login --profile main$"):
            events._no_event("main")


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
    assert client._borrowed_senders == {}


@pytest.mark.asyncio
async def test_a_fill_that_cannot_reach_telegram_is_retried(telegram, monkeypatch):
    from test_broker_fill import create_request

    async with connected(telegram) as client:
        await client(READ())
        transport = PoolTransport(client, State.discover(), str(USER_ID), b"")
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


@pytest.mark.asyncio
async def test_a_fill_whose_connection_drops_after_sending_stays_uncertain(telegram):
    from test_broker_fill import create_request

    async with connected(telegram) as client:
        await client(READ())
        transport = PoolTransport(client, State.discover(), str(USER_ID), b"")
        await transport.snapshot()
        telegram.silent = {"CreateChannelRequest"}
        action = Action.parse(create_request() | {"accountId": str(USER_ID)})
        filling = asyncio.create_task(transport.execute_locked(action))
        await until(lambda: "CreateChannelRequest" in telegram.seen)
        telegram.drop()

        assert (await filling)["outcome"] == "uncertain"
        assert telegram.seen.count("CreateChannelRequest") == 1


# Found in review


@pytest.mark.asyncio
async def test_a_connection_that_goes_silent_during_a_call_is_replaced(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"*"}
        with pytest.raises(ConnectionLost):
            await asyncio.wait_for(client(READ()), 3)
        telegram.silent = set()
        await client(READ())
        assert telegram.connections >= 2


@pytest.mark.asyncio
async def test_a_slow_answer_on_a_working_connection_is_not_cut_off(telegram):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"SendMessageRequest"}
        sending = asyncio.create_task(client(message()))
        await asyncio.sleep(1.5)
        assert not sending.done()
        assert telegram.connections == 1
        sending.cancel()


@pytest.mark.asyncio
async def test_a_closed_stderr_does_not_stop_the_owner(telegram, monkeypatch):
    class Closed(io.StringIO):
        def write(self, _text):
            raise BrokenPipeError("stderr closed")

    async with connected(telegram) as client:
        await client(READ())
        with monkeypatch.context() as patch:
            patch.setattr("sys.stderr", Closed())
            await break_connection(telegram, client)
            await client(READ())
        assert client.owner.connections == 2


@pytest.mark.asyncio
async def test_an_owner_that_ends_by_mistake_says_so_at_once(telegram, monkeypatch):
    async with connected(telegram) as client:
        await client(READ())

        async def broken(*_):
            raise RuntimeError("bug")

        monkeypatch.setattr(client.owner, "_pause", broken)
        await telegram.stop()
        await until(client.owner._task.done)
        with pytest.raises(TelegramOffline, match="RuntimeError: bug.* restart$"):
            await asyncio.wait_for(client(READ()), 0.2)


@pytest.mark.asyncio
async def test_catching_up_cannot_cause_endless_reconnects(telegram, monkeypatch):
    monkeypatch.setattr(connection, "STABLE_SECONDS", 1.0)
    async with connected(telegram) as client:
        await client(READ())
        await asyncio.sleep(1.1)
        # Telethon disconnects when it can't read this answer.
        telegram.unreadable = {"GetDifferenceRequest"}
        telegram.drop()
        await asyncio.sleep(1.5)
        assert client.owner.connections <= 4
        await client(READ())


@pytest.mark.asyncio
async def test_a_dropped_invite_is_reported_as_unconfirmed(telegram, monkeypatch):
    async with connected(telegram) as client:
        await client(READ())
        telegram.silent = {"AddChatUserRequest"}
        monkeypatch.setattr(groups, "get_marked_id", lambda _: -5)
        users = [types.User(user, access_hash=1, first_name="u") for user in (11, 12)]
        chat = SimpleNamespace(id=5, title="Group")
        inviting = asyncio.create_task(
            groups._invite_to_basic_group(client, chat, users, 0, 5, [11, 12])
        )
        await until(lambda: "AddChatUserRequest" in telegram.seen)
        telegram.drop()
        report = json.loads(await inviting)
        assert report["unconfirmed"] == [11]
        assert telegram.seen.count("AddChatUserRequest") == 1


@pytest.mark.asyncio
async def test_tools_that_skip_failed_lookups_stop_when_offline(telegram, monkeypatch):
    async with connected(telegram) as client:
        await client(READ())
        await telegram.stop()
        await until(lambda: client.owner.state == "offline")
        monkeypatch.setattr(runtime, "clients", {"main": client})
        looked_up = []

        async def look_up(identifier, _client):
            looked_up.append(identifier)
            raise TelegramOffline("offline")

        monkeypatch.setattr(profile, "resolve_entity", look_up)
        monkeypatch.setattr(profile, "ensure_connected", client.is_user_authorized, raising=False)
        # Skipping a user here would save the wrong privacy list.
        result = await profile.set_privacy_settings(key="phone", allow_users=[1, 2, 3])
        assert json.loads(result)["error"]["type"] == "offline"
        assert len(looked_up) <= 1


@pytest.mark.asyncio
async def test_missed_messages_are_not_delayed_by_a_failed_attempt(telegram, monkeypatch):
    monkeypatch.setattr(connection, "STABLE_SECONDS", 1.0)
    async with connected(telegram) as client:
        await client(READ())
        await asyncio.sleep(1.1)
        await telegram.stop()
        await asyncio.sleep(0.5)  # Several attempts fail.
        before = telegram.seen.count("GetDifferenceRequest")
        await telegram.start()
        await until(lambda: client.owner.state == "ready")
        await until(lambda: telegram.seen.count("GetDifferenceRequest") > before, seconds=0.5)


@pytest.mark.asyncio
@pytest.mark.parametrize("transfer", [True, False])
async def test_a_check_waits_longer_behind_a_slow_file_part(telegram, monkeypatch, transfer):
    monkeypatch.setattr(connection, "TRANSFER_CHECK_TIMEOUT_SECONDS", 5.0)
    async with connected(telegram) as client:
        await client(READ())
        # A slow upload holds back its own answer and the check's.
        telegram.silent = {"*"}
        request = functions.upload.SaveFilePartRequest(1, 0, b"x") if transfer else READ()
        sending = asyncio.create_task(client(request))
        await asyncio.wait({sending}, timeout=2)
        assert sending.done() is not transfer
        sending.cancel()
        await asyncio.gather(sending, return_exceptions=True)
