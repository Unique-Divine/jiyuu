"""Run the Telegram MCP client, the daemon, or a command that manages the daemon."""

import argparse
import asyncio
import math
import os
import sys
import time

from .install_guard import UnsafeInstallationError, assert_safe_distribution
from .migrate import inherited_settings, migrate_inherited
from .migration_sources import SESSION_KEY, STORED
from .session_store import (
    LOGIN_REQUIRED_EXIT,
    RETRY_LATER_EXIT,
    AuthorizationInUse,
    LoginRequired,
    ProfileMissing,
    State,
    StoreError,
    container_command,
    drop_old_logins,
    TelegramUnavailable,
    lock_authorization,
    lock_file,
    login_required,
    read_profile,
    resolve_helper,
    verify_authorization,
)

USAGE = """\
Usage: telegram-mcp                         connect an MCP client to the daemon
       telegram-mcp login [--profile LABEL] [--qr | --phone]
       telegram-mcp status
       telegram-mcp restart
       telegram-mcp stop
       telegram-mcp serve [ALLOWED_ROOT ...]  run the daemon in the foreground
       telegram-mcp service install [--accounts LABEL,LABEL]
       telegram-mcp --doctor"""


async def doctor() -> int:
    requested, settings = inherited_settings()
    state = State.discover()
    try:
        resolve_helper(state, download=False)
    except StoreError as error:
        print(str(error))
        if any(SESSION_KEY.fullmatch(key) for key in settings):
            print("Legacy launch settings detected. Start Telegram MCP to migrate them.")
        return 1
    print("encrypt-secrets helper available.")
    for label in requested or ("default",):
        try:
            profile = read_profile(state, label)
        except ProfileMissing:
            print(f"Encrypted Telegram profile {label!r} is missing.")
            if any(SESSION_KEY.fullmatch(key) for key in settings):
                print(
                    "Legacy launch settings detected. Start Telegram MCP or run telegram-mcp-migrate --help."
                )
            else:
                print(login_required(label, "is missing"))
            return 1
        session = profile.session()
        try:
            with lock_authorization(state, session):
                identity = await verify_authorization(session, profile.api_id, profile.api_hash)
        except AuthorizationInUse:
            print(f"Encrypted Telegram profile {label!r} is in use.")
            continue
        if identity != profile.user_id:
            raise StoreError("Telegram authorization does not match the encrypted profile")
        print(f"Encrypted Telegram profile {label!r} authenticated.")
    return 0


def _respect_flood_wait(state: State) -> None:
    """Do not ask Telegram again too early, however often something starts the daemon."""
    try:
        left = float(state.flood_wait.read_text()) - time.time()
    except (OSError, ValueError):
        return
    if left > 0:
        raise TelegramUnavailable("FloodWaitError", math.ceil(left))
    state.flood_wait.unlink(missing_ok=True)


def serve(argv: list[str]) -> None:
    from .daemon import listener_pid

    state = State.discover()
    conflict = "Telegram MCP daemon is already running"
    # A client holds this lock for an instant while it checks for a daemon.
    with lock_file(state, "mcp-http.lock", conflict, timeout=1):
        if listener_pid(state.mcp_socket) is not None:
            raise StoreError(conflict)
        state.start_error.unlink(missing_ok=True)
        try:
            _respect_flood_wait(state)
            labels = asyncio.run(migrate_inherited(state))
            from .runner import main as run

            run(argv, state, labels)
        except StoreError as error:
            if isinstance(error, TelegramUnavailable) and error.seconds:
                state.flood_wait.write_text(str(time.time() + error.seconds))
            state.start_error.write_text(str(error))
            raise


async def login(argv: list[str]) -> None:
    from session_string_generator import enroll

    from . import daemon

    label = await enroll(argv)
    state = State.discover()
    running = await daemon.status(state)
    if running is not None and (running.accounts is None or label in running.accounts):
        print("Restarting the Telegram MCP daemon with this login...")
        await daemon.restart(state)
    elif running is not None and container_command():
        print(
            "The running daemon does not use this account yet. Add it to "
            f"{STORED} in .env, and then run: docker compose up -d"
        )
    elif running is not None:
        print(
            "The running Telegram MCP daemon does not use this account yet. To add it, see "
            "https://github.com/Unique-Divine/jiyuu/tree/main/mcp/telegram#choose-accounts"
        )
    elif container_command():
        print(
            "The container's daemon uses this login when it starts. "
            "If it is already running, run: docker compose restart"
        )
    else:
        print("The Telegram MCP daemon starts when an MCP client connects.")


def main() -> None:
    argv = sys.argv[1:]
    command = argv[0] if argv else None
    if "-h" in argv or "--help" in argv:
        # `login` has options of its own to describe.
        if command != "login":
            print(USAGE)
            return
    if container_command():
        # `docker exec` passes on what .env sets. docker/serve.py reports it.
        drop_old_logins()
    try:
        assert_safe_distribution()
        if os.name != "posix":
            raise StoreError(
                "Telegram MCP needs Unix sockets, so it does not run on native Windows. "
                "Install and log in inside WSL: https://learn.microsoft.com/windows/wsl/install"
            )
        if argv == ["--doctor"]:
            raise SystemExit(asyncio.run(doctor()))
        if command == "login":
            asyncio.run(login(argv[1:]))
        elif argv in (["status"], ["stop"], ["restart"]):
            from . import daemon

            run = {"status": daemon.show, "stop": daemon.stop, "restart": daemon.restart}[argv[0]]
            raise SystemExit(asyncio.run(run(State.discover())))
        elif argv[:2] == ["service", "install"]:
            from .daemon import install_service

            parser = argparse.ArgumentParser(prog="telegram-mcp service install")
            parser.add_argument(
                "--accounts", default=os.environ.get(STORED, "").strip() or "default"
            )
            install_service(parser.parse_args(argv[2:]).accounts)
        elif command == "serve":
            serve(argv[1:])
        # Launchers from before `serve` select the daemon with these settings.
        elif "1" in (os.environ.get("TELEGRAM_MCP_SHARED"), os.environ.get("TELEGRAM_BROKER")):
            serve(argv)
        elif argv:
            raise StoreError(f"Unknown or incomplete command: {argv[0]!r}.\n{USAGE}")
        else:
            from .client import run_client

            run_client()
    except LoginRequired as error:
        print(error, file=sys.stderr)
        raise SystemExit(LOGIN_REQUIRED_EXIT) from None
    except TelegramUnavailable as error:
        print(error, file=sys.stderr)
        raise SystemExit(RETRY_LATER_EXIT) from None
    except (StoreError, UnsafeInstallationError) as error:
        raise SystemExit(str(error)) from None
    except OSError as error:
        raise SystemExit(f"Telegram MCP failed: {error}") from None


if __name__ == "__main__":
    main()
