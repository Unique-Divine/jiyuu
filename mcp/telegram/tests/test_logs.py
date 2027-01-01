"""Tests for `telegram-mcp logs`, and for the failures that it explains."""

import asyncio
from contextlib import asynccontextmanager
from datetime import datetime, timedelta, timezone
import json
import logging
import os
import sys

from mcp import ClientSession
from mcp.client.stdio import stdio_client
from mcp.server.fastmcp import FastMCP
from mcp.types import (
    CallToolRequest,
    CallToolRequestParams,
    CallToolResult,
    Implementation,
    TextContent,
)
import pytest
from telethon import TelegramClient, errors, functions, types

from telegram_mcp import call_history, connection, logs, runtime
from telegram_mcp.call_history import History, failed, tool_call
from telegram_mcp.request_policy import PolicyTelegramClient

CLAUDE = "aaaaaaaa-1111-4111-8111-111111111111"
CODEX = "bbbbbbbb-2222-7222-8222-222222222222"
MARKER = "zqmarkerzq"


@pytest.fixture
def history(monkeypatch):
    for name in logs.AGENT_VARIABLES:
        monkeypatch.delenv(name, raising=False)
    history = History(call_history.default_root(), version="3.3.0")
    monkeypatch.setattr(call_history, "_history", history)
    return history


@pytest.fixture
def show(history, capsys):
    def run(*args, status=0):
        assert history.flush()
        assert logs.show(list(args)) == status
        return [json.loads(line) for line in capsys.readouterr().out.splitlines()]

    return run


def add(history, tool, agent_id=None, *, error=None):
    call = history.call("mcp", tool, agent="codex" if agent_id else None, agent_id=agent_id)
    with tool_call(call):
        if error is not None:
            runtime.log_and_format_error(tool, error, chat_id=MARKER)
    call.finish("completed")
    return call


def raised(error):
    try:
        raise error
    except Exception as caught:
        return caught


def test_filters_choose_calls_and_keep_outages(history, show, monkeypatch):
    add(history, "get_me")
    add(history, "get_chat", CLAUDE)
    history.connection("default", "offline", "ConnectionError")
    wanted = add(history, "get_chat", CODEX, error=raised(errors.ChatIdInvalidError(None)))
    history.connection("default", "ready")

    def tools(*args):
        return [row.get("tool", row.get("state")) for row in show(*args)]

    assert tools() == ["get_me", "get_chat", "offline", "get_chat", "ready"]
    assert tools("-n", "1") == ["offline", "get_chat", "ready"]
    assert tools("--tool", "get_me") == ["get_me", "offline", "ready"]
    assert tools("--agent", CLAUDE[:8]) == ["get_chat", "offline", "ready"]
    monkeypatch.setenv("CODEX_THREAD_ID", CODEX)
    assert [row.get("agentId") for row in show("--self")] == [None, CODEX, None]

    (row,) = show("--id", wanted.id[:8])
    assert row["requestId"] == wanted.id
    assert (row["outcome"], row["code"]) == ("error", "chat_not_found")
    assert row["errorClass"] == "ChatIdInvalidError"
    assert row["where"][0].endswith("raised")
    assert "method" not in row and "seq" not in row


def test_self_is_one_exact_chat(history, show, monkeypatch, capsys):
    add(history, "get_me", CLAUDE)
    add(history, "get_me", CODEX)
    monkeypatch.setenv("CODEX_THREAD_ID", CODEX[:8])
    assert show("--self") == []
    monkeypatch.setenv("CODEX_THREAD_ID", CODEX)
    monkeypatch.setenv("CLAUDE_CODE_SESSION_ID", CLAUDE)
    with pytest.raises(SystemExit):
        logs.show(["--self"])
    assert "belongs to two" in capsys.readouterr().err


def test_since_prints_everything_in_that_time(history, show, monkeypatch):
    now = datetime.now(timezone.utc)
    monkeypatch.setattr(call_history, "_date_now", lambda: now - timedelta(hours=3))
    add(history, "get_me")
    monkeypatch.setattr(call_history, "_date_now", lambda: now)
    for _ in range(25):
        add(history, "get_chat")
    assert len(show()) == 20
    assert len(show("--since", "1h")) == 25
    assert len(show("--since", "4h")) == 26
    assert len(show("--since", "4h", "-n", "3")) == 3
    assert len(show("--since", (now - timedelta(hours=1)).isoformat()[:19] + "Z")) == 25


def test_history_from_before_these_fields_and_cut_off_rows(history, show):
    root = history.root
    root.mkdir(mode=0o700, parents=True)
    now = datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
    old = {"schema": 1, "ts": now, "surface": "mcp", "method": "get_me"}
    first = {**old, "requestId": "1" * 36}
    rows = [
        {**first, "event": "call.start", "outcome": "started"},
        {**first, "event": "call.end", "outcome": "error", "code": "tool_error"},
        {**old, "requestId": "2" * 36, "event": "call.start", "outcome": "started"},
    ]
    path = root / f"mcp-{now[:10]}.jsonl"
    path.touch(0o600)
    path.write_text("".join(json.dumps(row) + "\n" for row in rows) + '{"schema":1,"ts"')
    assert [(row["tool"], row["outcome"]) for row in show()] == [
        ("get_me", "error"),
        ("get_me", "unfinished"),
    ]


def test_a_failed_call_lists_its_telegram_requests(history, show):
    call = add(
        history, "get_chats", error=raised(ValueError("Request was unsuccessful 5 time(s)"))
    )
    for _ in range(2):
        history.call("rpc", "messages.getDialogs", parent_id=call.id).finish("error")
    (row,) = show()
    assert row["code"] == "telegram_unavailable"
    assert row["telegram"] == [{"method": "messages.getDialogs", "outcome": "error", "count": 2}]


def test_no_history_and_bad_usage(history, capsys):
    assert logs.show([]) == 0
    assert logs.show(["--id", "4f2a91c0"]) == 1
    output = capsys.readouterr()
    assert output.out == "" and str(history.root) in output.err
    assert not history.root.exists()
    for args in (["--self"], ["--since", "soon"], ["-n", "0"], ["--self", "--agent", "x"]):
        with pytest.raises(SystemExit) as caught:
            logs.show(args)
        assert caught.value.code == 2


@pytest.mark.parametrize(
    "error, code",
    [
        (errors.PeerIdInvalidError(None), "chat_not_found"),
        (runtime.EntityNotFound(MARKER), "chat_not_found"),
        (errors.ChannelPrivateError(None), "chat_private"),
        (errors.UsernameNotOccupiedError(None), "username_not_found"),
        (errors.UsernameInvalidError(None), "username_invalid"),
        (runtime.AccountError("Unknown account"), "unknown_account"),
        (asyncio.TimeoutError(), "timeout"),
        (errors.ServerError(None, MARKER), "telegram_unavailable"),
        (errors.AuthKeyUnregisteredError(None), "login_revoked"),
        (RuntimeError(MARKER), "tool_error"),
    ],
)
def test_each_error_has_a_reason_and_an_id(history, show, error, code):
    call = history.call("mcp", "get_chat")
    with tool_call(call):
        text = runtime.log_and_format_error("get_chat", raised(error), query=MARKER)
    call.finish("completed")
    answer = json.loads(text)["error"]
    assert (answer["type"], answer["requestId"]) == (code, call.id)
    assert ("detail" in answer) == (code == "tool_error") == (f"logs --id {call.id}" in text)
    assert show()[0]["code"] == code
    assert MARKER not in text


async def results(history, *tools):
    server = FastMCP("fixture")
    for tool in tools:
        server.tool()(tool)
    call_history.install_mcp_hook(server)
    handler = server._mcp_server.request_handlers[CallToolRequest]
    return [
        (
            await handler(
                CallToolRequest(
                    method="tools/call", params=CallToolRequestParams(name=tool.__name__)
                )
            )
        ).root
        for tool in tools
    ]


@pytest.mark.asyncio
async def test_only_a_complete_failure_is_an_mcp_error(history, show):
    async def refused() -> str:
        return failed("Error: pick a chat.", "validation_error")

    async def partial() -> str:
        return json.dumps({"added": 1, "stopped_early": failed("no", "chat_private")})

    async def fine() -> str:
        return "Error: this is what a message says"

    found = await results(history, refused, partial, fine)
    assert [result.isError for result in found] == [True, False, False]
    assert [row["outcome"] for row in show()] == ["denied", "error", "completed"]


EXHAUSTED = ValueError("Request was unsuccessful 5 time(s)")
READ = functions.users.GetFullUserRequest(types.InputUserSelf())
LINK = functions.channels.ExportMessageLinkRequest(types.InputChannelEmpty(), 1)
WRITE = functions.messages.ExportChatInviteRequest(types.InputPeerSelf())


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "replies, marked",
    [
        # The lookup before a change fails, so nothing changed.
        ([(READ, asyncio.TimeoutError())], True),
        ([(READ, EXHAUSTED)], True),
        ([(LINK, asyncio.TimeoutError())], True),
        # Telegram refuses the change, or it was never sent.
        ([(WRITE, errors.ChatAdminRequiredError(None))], True),
        ([(WRITE, errors.FloodWaitError(None, 60))], True),
        ([(WRITE, connection.TelegramOffline("offline"))], True),
        ([(WRITE, ValueError("Could not find the input entity"))], True),
        # The answer to the change is missing.
        ([(WRITE, asyncio.TimeoutError())], False),
        ([(WRITE, EXHAUSTED)], False),
        ([(WRITE, errors.ServerError(None, "x"))], False),
        ([(WRITE, connection.OutcomeUnknown("lost"))], False),
        # The change was made, and something after it failed.
        ([(WRITE, None), (READ, errors.ChannelPrivateError(None))], False),
    ],
)
@pytest.mark.parametrize("caught", [True, False])
async def test_only_a_failure_that_changed_nothing_is_an_mcp_error(
    history, monkeypatch, replies, marked, caught
):
    answers = iter([reply for _, reply in replies])

    async def reply(self, request, ordered=False, flood_sleep_threshold=None):
        if (answer := next(answers)) is not None:
            raise answer

    monkeypatch.setattr(TelegramClient, "__call__", reply)
    client = object.__new__(PolicyTelegramClient)

    async def change() -> str:
        try:
            for request, _ in replies:
                await client(request)
        except Exception as error:
            if caught:
                return runtime.log_and_format_error("change", error)
            raise
        return "done"

    (result,) = await results(history, change)
    assert result.isError is marked
    assert json.loads(result.content[0].text)["error"]["requestId"]


@pytest.mark.asyncio
async def test_contacts_that_telegram_did_not_accept_are_a_failure(history, monkeypatch):
    async def reply(self, request, ordered=False, flood_sleep_threshold=None):
        return types.contacts.ImportedContacts([], [], [0], [])

    monkeypatch.setattr(TelegramClient, "__call__", reply)
    client = object.__new__(PolicyTelegramClient)

    async def add_contact() -> str:
        await client(functions.contacts.ImportContactsRequest([]))
        return failed("Contact not added.", "tool_error")

    (result,) = await results(history, add_contact)
    assert result.isError


def test_the_log_leaves_out_what_other_packages_quote():
    def line(name, text, *args):
        try:
            raise ValueError(MARKER)
        except ValueError:
            error = sys.exc_info()
        record = logging.LogRecord(name, logging.WARNING, "users.py", 7, text, args, error)
        return runtime.LogFormatter().format(record)

    told = line("telethon.client.users", "Telegram has issues %s: %s", "ServerError", MARKER)
    assert told.endswith("Telegram has issues %s: %s (users:7, ValueError)")
    assert line("root", f"Failed to validate request: {MARKER}").endswith("(users:7, ValueError)")
    ours = logging.LogRecord("telegram_mcp", logging.ERROR, "x.py", 1, "get_me: %s", ("a",), None)
    assert runtime.LogFormatter().format(ours).endswith("telegram_mcp - get_me: a")


@pytest.mark.asyncio
async def test_arguments_that_do_not_fit_are_not_repeated(history, show):
    server = FastMCP("fixture")

    @server.tool()
    async def send_message(chat_id: int, message: str) -> str:
        return "sent"

    call_history.install_mcp_hook(server)
    handler = server._mcp_server.request_handlers[CallToolRequest]
    for name, arguments, code, named in [
        ("send_message", {"message": MARKER}, "validation_error", "chat_id"),
        ("send_message", {"chat_id": 1, "message": [MARKER]}, "validation_error", "message"),
        (MARKER, {}, "unknown_method", "no tool"),
    ]:
        params = CallToolRequestParams(name=name, arguments=arguments)
        result = (await handler(CallToolRequest(method="tools/call", params=params))).root
        assert isinstance(result, CallToolResult) and isinstance(result.content[0], TextContent)
        error = json.loads(result.content[0].text)["error"]
        assert result.isError and MARKER not in result.model_dump_json()
        assert error["type"] == code and named in error["message"] and error["requestId"]
    assert [row["outcome"] for row in show()] == ["denied"] * 3


@pytest.mark.asyncio
async def test_an_uncaught_error_does_not_reach_the_answer(history, show):
    async def broken() -> str:
        raise RuntimeError(MARKER)

    (result,) = await results(history, broken)
    (row,) = show()
    assert result.isError and MARKER not in result.model_dump_json()
    assert json.loads(result.content[0].text)["error"]["requestId"] == row["requestId"]
    assert row["errorClass"] == "RuntimeError"


@pytest.mark.asyncio
@pytest.mark.parametrize("identifier", [-5, 5, "@someone"])
async def test_a_lookup_that_telegram_could_not_answer_is_not_a_wrong_id(monkeypatch, identifier):
    class Client:
        async def get_entity(self, entity):
            raise ValueError("Request was unsuccessful 5 time(s)")

        get_input_entity = get_entity

        async def get_dialogs(self):
            return []

    for resolve in (runtime.resolve_entity, runtime.resolve_input_entity):
        with pytest.raises(ValueError) as caught:
            await resolve(identifier, Client())
        answer = json.loads(runtime.log_and_format_error("get_chat", caught.value))["error"]
        assert answer["type"] == "telegram_unavailable"


def test_connection_errors_keep_only_safe_text():
    assert connection._describe(RuntimeError(MARKER)) == "RuntimeError"
    assert connection._describe(connection.StoreError(MARKER)) == "StoreError"
    assert connection._describe(OSError(101, MARKER)) == "OSError: Network is unreachable"


@pytest.mark.asyncio
@pytest.mark.parametrize("broken", ["_row", "_enqueue"])
async def test_a_broken_history_changes_nothing(history, monkeypatch, broken):
    def fail(*args, **kwargs):
        raise OSError("no history")

    async def refused() -> str:
        return failed("Error: pick a chat.", "validation_error")

    monkeypatch.setattr(history, broken, fail)
    history.connection("default", "ready")
    (result,) = await results(history, refused)
    assert result.isError and result.content[0].text == "Error: pick a chat."


@pytest.mark.asyncio
async def test_a_recording_problem_does_not_replace_the_answer(history, monkeypatch):
    def broken(*args, **kwargs):
        raise TypeError("recording is broken")

    async def refused() -> str:
        return runtime.log_and_format_error("refused", raised(errors.ChannelPrivateError(None)))

    monkeypatch.setattr(call_history.traceback, "extract_tb", broken)
    (result,) = await results(history, refused)
    assert json.loads(result.content[0].text)["error"]["type"] == "chat_private"


def test_the_old_error_file_goes_30_days_after_its_last_entry(history):
    history.root.mkdir(mode=0o700, parents=True)
    old = history.root / call_history.OLD_ERROR_FILE
    old.write_text("inputs")
    history._prune_expired()
    assert old.exists()
    month_ago = datetime.now().timestamp() - 30.1 * 86400
    os.utime(old, (month_ago, month_ago))
    history._prune_expired()
    assert not old.exists()


@asynccontextmanager
async def connect(machine, name, **env):
    async with (
        stdio_client(machine.params(**env)) as (reader, writer),
        ClientSession(
            reader, writer, client_info=Implementation(name=name, version="1")
        ) as client,
    ):
        await client.initialize()
        yield client


@pytest.mark.asyncio
async def test_each_chat_finds_its_own_calls_through_an_outage(machine):
    (machine.home / "offline").touch()

    def read(**env):
        done = machine.command("logs", "--self", **env)
        assert done.returncode == 0, done.stderr
        return [json.loads(line) for line in done.stdout.splitlines()]

    async with (
        connect(machine, "claude-code", CLAUDE_CODE_SESSION_ID=CLAUDE) as claude,
        connect(machine, "codex") as codex,
    ):
        down = await claude.call_tool("get_me", {})
        assert down.isError
        (machine.home / "offline").unlink()
        await claude.call_tool("get_me", {})
        missing = await codex.call_tool(
            "get_chat", {"chat_id": f"@{MARKER}"}, meta={"threadId": CODEX}
        )
        answer = json.loads(missing.content[0].text)["error"]
        assert missing.isError and answer["type"] == "chat_not_found"
        await asyncio.sleep(0.3)

        mine = read(CLAUDE_CODE_SESSION_ID=CLAUDE)
        calls = [row for row in mine if row["event"] == "call"]
        assert [(row["tool"], row.get("code")) for row in calls] == [
            ("get_me", "offline"),
            ("get_me", None),
        ]
        # Neither agent asked for these, but they explain the failure.
        states = [row["state"] for row in mine if row["event"] == "connection"]
        assert states == ["offline", "ready"]
        assert {row["agent"] for row in calls} == {"claude-code"}
        theirs = [row for row in read(CODEX_THREAD_ID=CODEX) if row["event"] == "call"]
        assert [row["requestId"] for row in theirs] == [answer["requestId"]]
        assert theirs[0]["agent"] == "codex"
    for path in (machine.home / "b").rglob("*"):
        if path.is_file():
            assert MARKER.encode() not in path.read_bytes(), path


@pytest.mark.asyncio
async def test_group_history_only_records_known_selectors(history, show):
    handler = runtime.mcp._mcp_server.request_handlers[CallToolRequest]
    for name, args in [
        ("message_send", {"action": "text", "text": MARKER}),
        ("message_read", {}),
        ("message_wait", {"mode": "settled", "extra": False}),
        ("search", {"kind": "gifs"}),
        ("account_edit", {"action": MARKER}),
    ]:
        result = (
            await handler(
                CallToolRequest(
                    method="tools/call", params=CallToolRequestParams(name=name, arguments=args)
                )
            )
        ).root
        assert isinstance(result, CallToolResult) and result.isError
    rows = show()
    assert [r.get("action") for r in rows] == ["text", "messages", "settled", "gifs", None]
    assert MARKER not in json.dumps(rows)
    assert all(r["code"] == "validation_error" for r in rows)


@pytest.mark.asyncio
async def test_unknown_argument_name_only_reaches_caller(machine):
    key = "privatehash123"
    async with connect(machine, "codex") as client:
        result = await client.call_tool("chat_manage", {"action": "join_by_invite", key: True})
        assert result.isError and key in result.content[0].text
    assert machine.command("stop").returncode == 0
    logs = machine.run.parent / "logs"
    assert (logs / "service.log").exists() and list(logs.glob("mcp-*.jsonl"))
    for path in logs.iterdir():
        if path.is_file():
            assert key.encode() not in path.read_bytes()
