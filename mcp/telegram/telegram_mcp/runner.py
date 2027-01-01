"""Application entrypoints for the Telegram MCP server."""

from telegram_mcp.install_guard import UnsafeInstallationError, assert_safe_distribution

try:
    assert_safe_distribution()
except UnsafeInstallationError as exc:
    raise SystemExit(str(exc)) from None

import asyncio
from collections.abc import Collection
from contextlib import AsyncExitStack, suppress
from importlib.resources import files as resource_files
import os
from pathlib import Path
import sys
from traceback import extract_tb

from mcp.server.fastmcp import FastMCP
import nest_asyncio

from telegram_mcp import call_history, manual_invites, runtime, server_info
from telegram_mcp.bot_identity import BotIdentity, for_broker
from telegram_mcp.broker import Broker, listen
from telegram_mcp.connection import ConnectionOwner, TelegramOffline, WrongAccount
from telegram_mcp.fill import PoolTransport
from telegram_mcp.http_service import serve_mcp
from telegram_mcp.request_policy import PolicyTelegramClient
from telegram_mcp.runtime import clients, mcp, warm_dialogs
from telegram_mcp.session_store import (
    Profile,
    State,
    StoreError,
    lock_authorization,
    validate_identity,
)
import telegram_mcp.tools  # noqa: F401 - registers MCP tools via decorators
from telegram_mcp.tools.events import register_incoming_handlers


# MCP clients can give up on a server that takes 10 seconds to start.
STARTUP_WAIT_SECONDS = 4.0


def _start_owner(label: str, client: PolicyTelegramClient, profile: Profile) -> ConnectionOwner:
    """Give the client a task that keeps it connected."""

    async def verify(connected) -> None:
        me = await connected.get_me()
        if me is None:
            # Telethon hides why. The next login check gets the reason.
            raise ConnectionError("Telegram returned no profile")
        try:
            validate_identity(me, profile.user_id)
        except StoreError as error:
            raise WrongAccount(str(error)) from None

    owner = client.owner = ConnectionOwner(client, label, verify)
    owner.start()
    return owner


async def _refusal(owner: ConnectionOwner) -> StoreError | None:
    """Why Telegram rejects this login, or None if it doesn't or can't be reached yet."""
    with suppress(TelegramOffline):
        await owner.wait(STARTUP_WAIT_SECONDS)
    return owner.refusal


async def _require_a_usable_login(owners: list[ConnectionOwner]) -> None:
    """Refuse to start if Telegram rejects every login, which only the user can repair.

    Otherwise the daemon starts, even without Telegram. Calls that can't work
    report the reason, and a rejected login doesn't take the others down.
    """
    refusals = await asyncio.gather(*(_refusal(owner) for owner in owners))
    if refusals[0] is not None and None not in refusals:
        raise refusals[0]


async def _main(state: State, profiles: dict[str, Profile]) -> None:
    broker_enabled = os.environ.get("TELEGRAM_BROKER") == "1"
    try:
        bot = BotIdentity()
        if broker_enabled:
            bot = for_broker(state, {profile.user_id for profile in profiles.values()})
        async with AsyncExitStack() as stack:
            for profile in profiles.values():
                stack.enter_context(lock_authorization(state, profile.session()))
            stack.push_async_callback(_disconnect_clients)
            labels = ", ".join(clients)
            print(f"Starting {len(clients)} Telegram client(s) ({labels})...", file=sys.stderr)
            await _require_a_usable_login(
                [_start_owner(label, clients[label], p) for label, p in profiles.items()]
            )
            if broker_enabled:
                photo = resource_files("telegram_mcp").joinpath("sai-chat-photo.jpg").read_bytes()
                accounts = {
                    str(profile.user_id): PoolTransport(
                        clients[label], state, str(profile.user_id), photo, bot
                    )
                    for label, profile in profiles.items()
                }
                manual_invites.active.update(
                    (id(owner.client), owner) for owner in accounts.values()
                )
                stack.callback(manual_invites.active.clear)
                await stack.enter_async_context(
                    listen(
                        state,
                        Broker(
                            {key: account.broker_snapshot for key, account in accounts.items()},
                            {key: account.dispatch for key, account in accounts.items()},
                        ),
                    )
                )

            async def _warm_cache(cl: PolicyTelegramClient) -> None:
                try:
                    if cl.owner is not None:
                        await cl.owner.wait(None, hurry=False)
                    await warm_dialogs(cl)
                except Exception:
                    print("Telegram entity cache warm failed", file=sys.stderr)

            # The owner worker scans dialogs for its first capacity report.
            # A concurrent startup scan hits the same Telegram read limit.
            if not broker_enabled:
                warm_task = asyncio.ensure_future(
                    asyncio.gather(*(_warm_cache(cl) for cl in clients.values()))
                )
                stack.push_async_callback(_cancel_cache_warm, warm_task)
            await mcp.prepare_catalog()
            print("Running MCP server...", file=sys.stderr)
            await serve_mcp(state, mcp, accounts=tuple(clients))
    except StoreError:
        raise
    except Exception as error:
        frame = extract_tb(error.__traceback__)[-1]
        raise StoreError(
            f"Telegram MCP could not start ({type(error).__name__} at "
            f"{Path(frame.filename).name}:{frame.lineno})"
        ) from None


async def _disconnect_clients() -> None:
    owners = [cl.owner for cl in clients.values() if cl.owner is not None]
    await asyncio.gather(*(owner.stop() for owner in owners), return_exceptions=True)


async def _cancel_cache_warm(task: asyncio.Future) -> None:
    task.cancel()
    await asyncio.gather(task, return_exceptions=True)


def _configure_broker_tools(server: FastMCP) -> None:
    # These tools create groups, add members, or join chats outside the
    # managed journal. Existing messaging, photo, invite-link, and admin
    # tools remain available.
    if isinstance(server, runtime.TelegramMCP):
        server.broker_mode = True
    for name in (
        "create_group",
        "create_channel",
        "subscribe_public_channel",
        "join_chat_by_link",
        "import_chat_invite",
    ):
        if server._tool_manager.get_tool(name) is not None:
            server._tool_manager.remove_tool(name)


def main(argv: list[str], state: State, labels: Collection[str]) -> None:
    """Run the daemon for ``labels`` until a signal or a drain stops it."""
    runtime._configure_allowed_roots_from_cli(argv)
    profiles = runtime.load_accounts(state, labels)
    register_incoming_handlers()
    if os.environ.get("TELEGRAM_BROKER") == "1":
        _configure_broker_tools(mcp)
    # Read the latest release in the background; the first tool result after
    # it lands carries a one-line notice if this version is behind.
    server_info.update_notifier().start()
    server_info.service_socket = state.mcp_socket
    call_history.configure(version=server_info.current_identity().version, transport="http")
    nest_asyncio.apply()
    asyncio.run(_main(state, profiles))
