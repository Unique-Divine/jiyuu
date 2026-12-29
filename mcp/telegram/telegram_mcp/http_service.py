"""Expose the FastMCP server on a private Unix HTTP socket."""

import asyncio
from collections.abc import Collection, Generator
from contextlib import contextmanager
import json
import os
import signal
import socket
import stat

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


class SocketServer(uvicorn.Server):
    @contextmanager
    def capture_signals(self):
        # serve_mcp owns shutdown so it can finish running calls before the
        # runner disconnects the shared Telegram clients.
        yield


class Calls:
    """Count running tool calls, and refuse new requests while draining."""

    def __init__(self) -> None:
        self.active = 0
        self.draining = False

    @contextmanager
    def running(self) -> Generator[None, None, None]:
        self.active += 1
        try:
            yield
        finally:
            self.active -= 1

    async def drain(self, timeout: float) -> bool:
        """Refuse new requests and report whether the running ones finished in time."""
        self.draining = True
        inbox.set_stopping(True)
        deadline = asyncio.get_running_loop().time() + timeout
        while self.active and asyncio.get_running_loop().time() < deadline:
            await asyncio.sleep(0.05)
        return not self.active

    def resume(self) -> None:
        self.draining = False
        inbox.set_stopping(False)


def _is_request(body: bytes) -> bool:
    """Whether the body is a JSON-RPC request, not a notification or a reply."""
    try:
        message = json.loads(body)
    except ValueError:
        return False
    return isinstance(message, dict) and "method" in message and "id" in message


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
    tasks: set[asyncio.Task[None]] = set()

    # The client sends `Host: localhost`. Newer MCP SDKs reject a Host
    # without a port by default, so allow exactly that host. The 0600
    # socket, not the Host header, limits who can connect.
    security = TransportSecuritySettings(
        enable_dns_rebinding_protection=True, allowed_hosts=["localhost"], allowed_origins=[]
    )
    app.settings.transport_security = security
    mcp_app: ASGIApp = app.streamable_http_app()

    # A call keeps running when its client disconnects, so count the handler as
    # well as the HTTP request that delivered it.
    call_tool = app._mcp_server.request_handlers[CallToolRequest]

    async def counted_call(request: CallToolRequest):
        with calls.running():
            return await call_tool(request)

    app._mcp_server.request_handlers[CallToolRequest] = counted_call

    async def drain_then_stop() -> None:
        if await calls.drain(DRAIN_TIMEOUT):
            stopping.set()
        elif not stopping.is_set():
            calls.resume()

    async def control(request: Request) -> JSONResponse:
        if request.url.path == "/drain":
            if request.method != "POST":
                return JSONResponse({"error": "Use POST"}, status_code=405)
            if not calls.draining:
                calls.draining = True
                task = asyncio.create_task(drain_then_stop())
                tasks.add(task)
                task.add_done_callback(tasks.discard)
        return JSONResponse(
            {
                "version": server_info.current_identity().version,
                "pid": os.getpid(),
                "draining": calls.draining,
                "accounts": list(accounts),
                "invocationId": os.environ.get("INVOCATION_ID"),
                "connectionSettings": sorted(
                    name for name in os.environ if name.startswith(CONNECTION_SETTINGS)
                ),
            }
        )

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

        if not _is_request(body):
            await mcp_app(scope, replay, send)
        elif calls.draining:
            response = JSONResponse({"error": "Telegram MCP is restarting"}, status_code=503)
            await response(scope, replay, send)
        else:
            with calls.running():
                await mcp_app(scope, replay, send)

    try:
        metadata = path.lstat()
    except FileNotFoundError:
        pass
    else:
        if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.getuid():
            raise StoreError("Telegram MCP socket path is not safe")
        path.unlink()
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        listener.bind(os.fspath(path))
        path.chmod(0o600)
        server = SocketServer(
            uvicorn.Config(
                endpoint,
                access_log=False,
                log_level="warning",
                proxy_headers=False,
                server_header=False,
                timeout_graceful_shutdown=10,
            )
        )

        async def shutdown() -> None:
            await stopping.wait()
            await calls.drain(DRAIN_TIMEOUT)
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
            calls.resume()
            for task in (shutdown_task, *tasks):
                task.cancel()
            await asyncio.gather(shutdown_task, *tasks, return_exceptions=True)
            if own_signals:
                for signum in (signal.SIGINT, signal.SIGTERM):
                    loop.remove_signal_handler(signum)
            path.unlink(missing_ok=True)
