"""Connect an MCP stdio client to the private Telegram MCP service."""

from collections.abc import AsyncIterable
from datetime import timedelta
import logging
import os
from pathlib import Path
import socket
import sys

import anyio
from anyio.abc import ObjectSendStream
import httpx
from mcp.client.streamable_http import streamablehttp_client
from mcp.server.stdio import stdio_server
from mcp.shared.message import SessionMessage

from .install_guard import UnsafeInstallationError, assert_safe_distribution
from .service import connect_or_start
from .session_store import State, StoreError


async def relay(
    source: AsyncIterable[SessionMessage | Exception],
    destination: ObjectSendStream[SessionMessage],
) -> None:
    async for message in source:
        if isinstance(message, Exception):
            raise StoreError("Telegram MCP transport returned an invalid message")
        await destination.send(message)


async def bridge(path: Path) -> None:
    def http_client(
        headers: dict[str, str] | None = None,
        timeout: httpx.Timeout | None = None,
        auth: httpx.Auth | None = None,
    ) -> httpx.AsyncClient:
        return httpx.AsyncClient(
            transport=httpx.AsyncHTTPTransport(uds=os.fspath(path)),
            headers=headers,
            timeout=timeout,
            auth=auth,
            trust_env=False,
        )

    async with (
        stdio_server() as (client_input, client_output),
        streamablehttp_client(
            "http://localhost/mcp",
            httpx_client_factory=http_client,
            sse_read_timeout=timedelta(minutes=5),
        ) as (service_input, service_output, _),
        anyio.create_task_group() as tasks,
    ):

        async def forward(source, destination) -> None:
            try:
                await relay(source, destination)
            finally:
                tasks.cancel_scope.cancel()

        tasks.start_soon(forward, client_input, service_output)
        tasks.start_soon(forward, service_input, client_output)


def run_client() -> None:
    if os.name != "posix" or not hasattr(socket, "AF_UNIX"):
        raise StoreError(
            "Telegram MCP shared service requires POSIX Unix sockets. Use --standalone."
        )
    try:
        path = connect_or_start(State.discover())
    except OSError:
        raise StoreError(
            "Could not prepare or connect to the Telegram MCP service socket"
        ) from None

    # Transport errors can contain request or response bodies.
    logging.disable(logging.CRITICAL)
    try:
        anyio.run(bridge, path)
    except Exception:
        raise StoreError("Telegram MCP stdio relay lost its connection to the service") from None


def main() -> None:
    print("telegram-mcp-bridge is deprecated. Use telegram-mcp.", file=sys.stderr)
    try:
        assert_safe_distribution()
        run_client()
    except (StoreError, UnsafeInstallationError) as error:
        raise SystemExit(str(error)) from None


if __name__ == "__main__":
    main()
