"""The stdio client against daemons that run inside the test process."""

import asyncio
from contextlib import asynccontextmanager
import json
import os
from pathlib import Path
import socket
import sys

import httpx
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.server.fastmcp import Context, FastMCP
from mcp.types import InitializeResult, ListRootsResult, Root
from pydantic import FileUrl
import pytest
from sse_starlette.sse import AppStatus
import uvicorn

from telegram_mcp.http_service import serve_mcp
from telegram_mcp.session_store import State


@pytest.fixture
def state(monkeypatch, tmp_path_factory):
    monkeypatch.setenv("BOKU_HOME", os.fspath(tmp_path_factory.mktemp("b")))
    # sse_starlette keeps this event for one loop, and each test has its own.
    monkeypatch.setattr(AppStatus, "should_exit_event", None, raising=False)
    return State.discover()


@asynccontextmanager
async def serving(state, app):
    stop = asyncio.Event()
    daemon = asyncio.create_task(serve_mcp(state, app, accounts=["default"], stop=stop))
    try:
        while not state.mcp_socket.exists():
            assert not daemon.done()
            await asyncio.sleep(0.01)
        yield daemon
    finally:
        stop.set()
        await asyncio.wait_for(daemon, 5)


class Client(ClientSession):
    greeting: InitializeResult


@asynccontextmanager
async def connect(state, **options):
    parameters = StdioServerParameters(
        command=sys.executable,
        args=["-m", "telegram_mcp.client"],
        env={"BOKU_HOME": os.fspath(state.tool.parent), "HOME": os.fspath(state.tool)},
    )
    async with stdio_client(parameters) as (reader, writer):
        async with Client(reader, writer, **options) as client:
            client.greeting = await client.initialize()
            yield client


def http(state):
    return httpx.AsyncClient(
        transport=httpx.AsyncHTTPTransport(uds=os.fspath(state.mcp_socket)),
        base_url="http://localhost",
    )


@pytest.mark.asyncio
async def test_two_clients_share_one_daemon(state):
    app = FastMCP("fixture")
    calls = []

    @app.tool()
    def counter(client: str) -> str:
        calls.append(client)
        return client

    async def query(label):
        async with connect(state) as client:
            result = await client.call_tool("counter", {"client": label})
            assert result.structuredContent == {"result": label}

    async with serving(state, app):
        await asyncio.wait_for(asyncio.gather(query("first"), query("second")), 10)
        await asyncio.wait_for(query("reconnected"), 10)
        # Each client ends its session when it exits.
        assert app.session_manager._server_instances == {}
    assert sorted(calls) == ["first", "reconnected", "second"]


@pytest.mark.asyncio
async def test_daemon_can_ask_the_mcp_client_for_roots_after_a_restart(state):
    async def roots(_context):
        return ListRootsResult(roots=[Root(uri=FileUrl("file:///project"))])

    def make_app():
        app = FastMCP("fixture")

        @app.tool()
        async def first_root(ctx: Context) -> str:
            return str((await ctx.session.list_roots()).roots[0].uri)

        return app

    async def query(client):
        result = await asyncio.wait_for(client.call_tool("first_root"), 10)
        assert result.structuredContent == {"result": "file:///project"}

    async with serving(state, make_app()):
        client_context = connect(state, list_roots_callback=roots)
        client = await client_context.__aenter__()
        await query(client)
    async with serving(state, make_app()):
        await query(client)
        await client_context.__aexit__(None, None, None)


@pytest.mark.asyncio
async def test_cancelled_call_stops_in_the_daemon(state):
    app = FastMCP("fixture")
    events = []

    @app.tool()
    async def slow() -> str:
        events.append("started")
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            events.append("cancelled")
            raise
        return "done"

    async with serving(state, app):
        process = await asyncio.create_subprocess_exec(
            sys.executable,
            "-m",
            "telegram_mcp.client",
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
        )
        assert process.stdin is not None and process.stdout is not None
        initialize = {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "fixture", "version": "1"},
        }
        cancel = {"method": "notifications/cancelled", "params": {"requestId": 1}}
        for message in (
            {"id": 0, "method": "initialize", "params": initialize},
            {"method": "notifications/initialized"},
            {"id": 1, "method": "tools/call", "params": {"name": "slow", "arguments": {}}},
            cancel,
            {"id": 2, "method": "ping"},
        ):
            if message is cancel:
                while not events:
                    await asyncio.sleep(0.02)
            process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}).encode() + b"\n")
        process.stdin.write(b"not json\n")
        replies = {}
        while 2 not in replies or None not in replies:
            reply = json.loads(await asyncio.wait_for(process.stdout.readline(), 10))
            replies[reply["id"]] = reply
        while events != ["started", "cancelled"]:
            await asyncio.sleep(0.02)
        process.stdin.close()
        assert await asyncio.wait_for(process.wait(), 5) == 0
    assert 1 not in replies
    assert replies[None]["error"]["code"] == -32700


@pytest.mark.asyncio
async def test_client_uses_a_daemon_without_health_and_asks_for_one_restart(state):
    """Release 3.0.2 served FastMCP's own app, without /health or /drain."""
    app = FastMCP("fixture")
    app.settings.transport_security = None

    @app.tool()
    def old() -> str:
        return "3.0.2"

    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(os.fspath(state.mcp_socket))
        state.mcp_socket.chmod(0o600)
        config = uvicorn.Config(app.streamable_http_app(), log_level="error")
        server = uvicorn.Server(config)
        daemon = asyncio.create_task(server.serve(sockets=[listener]))
        try:
            while not server.started:
                await asyncio.sleep(0.01)
            async with connect(state) as client:
                result = await client.call_tool("old")
                assert result.structuredContent == {"result": "3.0.2"}
                notice = client.greeting.instructions
            assert "before 3.1.0" in notice
            assert "uvx uniquedivine-telegram-mcp@latest restart" in notice
        finally:
            server.should_exit = True
            await asyncio.wait_for(daemon, 15)


@pytest.mark.asyncio
@pytest.mark.parametrize("path", ["/mcp", "/health", "/drain"])
async def test_daemon_rejects_foreign_host_and_origin(state, path):
    initialize = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "fixture", "version": "1"},
        },
    }
    async with serving(state, FastMCP("fixture")):
        async with http(state) as client:

            async def status(**headers):
                accept = {"accept": "application/json, text/event-stream"}
                method = "GET" if path == "/health" else "POST"
                response = await client.request(
                    method, path, json=initialize, headers={**accept, **headers}
                )
                return response.status_code

            assert await status(host="localhost:80") == 421
            assert await status(host="evil.example") == 421
            assert await status(origin="http://evil.example") == 403
            assert (await client.get("/health")).json()["draining"] is False
            assert await status() == 200
    assert not state.mcp_socket.exists()


@pytest.mark.asyncio
async def test_drain_refuses_while_a_tool_call_runs(state):
    app = FastMCP("fixture")
    release = asyncio.Event()

    @app.tool()
    async def upload() -> str:
        await release.wait()
        return "sent"

    @app.tool()
    async def wait_for_new_message() -> str:
        await asyncio.sleep(0.5)
        return "timeout"

    async with serving(state, app) as daemon, connect(state) as client:
        async with http(state) as control:
            running = asyncio.create_task(client.call_tool("upload"))
            await asyncio.sleep(0.3)
            assert (await control.post("/drain")).json()["draining"] is False
            assert (await asyncio.wait_for(client.list_tools(), 5)).tools
            release.set()
            assert (await running).structuredContent == {"result": "sent"}

            waiting = asyncio.create_task(client.call_tool("wait_for_new_message"))
            await asyncio.sleep(0.2)
            assert (await control.post("/drain")).json()["draining"] is True
            assert (await control.post("/mcp", json={"id": 1, "method": "x"})).status_code == 503
            assert (await waiting).structuredContent == {"result": "timeout"}
        await asyncio.wait_for(daemon, 5)


@pytest.mark.asyncio
async def test_unicode_line_separators_do_not_lose_the_reply(state):
    app = FastMCP("fixture")
    text = "a\u2028b\u2029c\u0085d"

    @app.tool()
    def separators() -> str:
        return text

    async with serving(state, app), connect(state) as client:
        assert (await client.call_tool("separators")).structuredContent == {"result": text}


@pytest.mark.asyncio
async def test_socket_is_private_before_it_appears_at_its_path(state, monkeypatch):
    seen = []
    chmod = Path.chmod

    def spy(path, mode):
        if path.is_socket():
            seen.append(state.mcp_socket.exists())
        chmod(path, mode)

    monkeypatch.setattr(Path, "chmod", spy)
    async with serving(state, FastMCP("fixture")):
        assert state.mcp_socket.stat().st_mode & 0o777 == 0o600
    assert seen == [False]
