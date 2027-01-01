"""Expose the FastMCP server on a private Unix HTTP socket."""

import asyncio
from collections.abc import Collection, Generator
from contextlib import contextmanager
import json
import logging
import os
import signal
import socket
import stat

import anyio
from mcp.server.fastmcp import FastMCP
from mcp.server.transport_security import TransportSecurityMiddleware, TransportSecuritySettings
from mcp.types import CallToolRequest
from starlette.requests import ClientDisconnect, Request
from starlette.responses import JSONResponse
from starlette.types import ASGIApp, Message, Receive, Scope, Send
import uvicorn

from telegram_mcp import inbox, server_info
from telegram_mcp.client_identity import CONNECTION_SETTINGS
from telegram_mcp.session_store import State, StoreError

DRAIN_TIMEOUT = 30.0
# These only read what has arrived, so they end early instead of delaying a stop.
WAIT_TOOLS = {"message_wait", "wait_for_new_message", "wait_for_settled_message"}


class SocketServer(uvicorn.Server):
    @contextmanager
    def capture_signals(self):
        # serve_mcp owns shutdown so it can finish running calls before the
        # runner disconnects the shared Telegram clients.
        yield


def _not_a_closed_stream(record: logging.LogRecord) -> bool:
    """The SDK logs a traceback whenever a session with an open event stream ends."""
    return not (record.exc_info and isinstance(record.exc_info[1], anyio.ClosedResourceError))


class Calls:
    """Count running requests, and refuse new ones while the daemon stops."""

    def __init__(self) -> None:
        self.active = 0
        self.busy = 0
        """Running tool calls that a stop would have to wait for."""
        self.draining = False

    @contextmanager
    def running(self, tool: str | None) -> Generator[None, None, None]:
        busy = tool is not None and tool not in WAIT_TOOLS
        self.active += 1
        self.busy += busy
        try:
            yield
        finally:
            self.active -= 1
            self.busy -= busy

    def drain(self) -> None:
        self.draining = True
        inbox.set_stopping(True)


def _request_tool(body: bytes) -> tuple[bool, str | None]:
    """Whether the body is a JSON-RPC request, and the tool it calls."""
    try:
        message = json.loads(body)
    except ValueError:
        return False, None
    if not isinstance(message, dict) or "method" not in message or "id" not in message:
        return False, None
    params = message.get("params")
    if message["method"] != "tools/call" or not isinstance(params, dict):
        return True, None
    return True, str(params.get("name"))


async def serve_mcp(
    state: State,
    app: FastMCP,
    *,
    accounts: Collection[str] = (),
    stop: asyncio.Event | None = None,
) -> None:
    path = state.mcp_socket
    loop = asyncio.get_running_loop()
    own_signals = stop is None
    stopping = stop if stop is not None else asyncio.Event()
    calls = Calls()
    # Names of settings only, because their values can hold a proxy password.
    identity = {
        "version": server_info.current_identity().version,
        "pid": os.getpid(),
        "accounts": list(accounts),
        # A terminal can run under systemd itself and pass its ID on.
        "invocationId": None if os.isatty(0) else os.environ.get("INVOCATION_ID"),
        "connectionSettings": sorted(
            name for name in os.environ if name.startswith(CONNECTION_SETTINGS)
        ),
    }

    # The client sends `Host: localhost`. Newer MCP SDKs reject a Host
    # without a port by default, so allow exactly that host. The 0600
    # socket, not the Host header, limits who can connect.
    security = TransportSecuritySettings(
        enable_dns_rebinding_protection=True, allowed_hosts=["localhost"], allowed_origins=[]
    )
    app.settings.transport_security = security
    logging.getLogger("mcp.server.streamable_http").addFilter(_not_a_closed_stream)
    mcp_app: ASGIApp = app.streamable_http_app()

    # A call keeps running when its client disconnects, so count the handler as
    # well as the HTTP request that delivered it.
    call_tool = app._mcp_server.request_handlers[CallToolRequest]

    async def counted_call(request: CallToolRequest):
        with calls.running(request.params.name):
            return await call_tool(request)

    app._mcp_server.request_handlers[CallToolRequest] = counted_call

    async def control(request: Request) -> JSONResponse:
        if request.url.path == "/drain":
            if request.method != "POST":
                return JSONResponse({"error": "Use POST"}, status_code=405)
            # Waiting for a long call would hold up every other agent. The next
            # newer client asks again.
            if not calls.busy:
                calls.drain()
                stopping.set()
        return JSONResponse({**identity, "draining": calls.draining})

    async def endpoint(scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await mcp_app(scope, receive, send)
            return
        request = Request(scope, receive)
        if scope["path"] in ("/health", "/drain"):
            refused = await TransportSecurityMiddleware(security).validate_request(request)
            await (refused or await control(request))(scope, receive, send)
            return
        if scope["method"] != "POST":
            await mcp_app(scope, receive, send)
            return

        try:
            body = await request.body()
        except ClientDisconnect:
            return
        unread: list[Message] = [{"type": "http.request", "body": body, "more_body": False}]

        async def replay() -> Message:
            return unread.pop() if unread else await receive()

        is_request, tool = _request_tool(body)
        if not is_request:
            await mcp_app(scope, replay, send)
        elif calls.draining:
            response = JSONResponse({"error": "Telegram MCP is restarting"}, status_code=503)
            await response(scope, replay, send)
        else:
            with calls.running(tool):
                await mcp_app(scope, replay, send)

    try:
        metadata = path.lstat()
    except FileNotFoundError:
        pass
    else:
        if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.getuid():
            raise StoreError("Telegram MCP socket path is not safe")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        state.last_daemon.touch(mode=0o600)
        state.last_daemon.write_text(json.dumps(identity))
        # Clients refuse a socket that isn't private, so make it private before
        # it appears at its path. The rename also replaces a stale socket.
        unready = path.with_name("mcp.new")
        unready.unlink(missing_ok=True)
        listener.bind(os.fspath(unready))
        unready.chmod(0o600)
        unready.replace(path)
        server = SocketServer(
            uvicorn.Config(
                endpoint,
                access_log=False,
                log_config=None,  # Use the log format of runtime.py.
                log_level="warning",
                proxy_headers=False,
                server_header=False,
                timeout_graceful_shutdown=10,
            )
        )

        async def shutdown() -> None:
            await stopping.wait()
            calls.drain()
            deadline = loop.time() + DRAIN_TIMEOUT
            while calls.active and loop.time() < deadline:
                await asyncio.sleep(0.05)
            # Each client holds an event stream open, and uvicorn waits for
            # open responses. Ending the sessions ends their streams.
            for transport in list(app.session_manager._server_instances.values()):
                await transport.terminate()
            server.should_exit = True

        if own_signals:
            for signum in (signal.SIGINT, signal.SIGTERM):
                loop.add_signal_handler(signum, stopping.set)
        shutdown_task = asyncio.create_task(shutdown())
        try:
            await server.serve(sockets=[listener])
        finally:
            inbox.set_stopping(False)
            shutdown_task.cancel()
            await asyncio.gather(shutdown_task, return_exceptions=True)
            if own_signals:
                for signum in (signal.SIGINT, signal.SIGTERM):
                    loop.remove_signal_handler(signum)
            path.unlink(missing_ok=True)
