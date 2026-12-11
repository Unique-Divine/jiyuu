"""Check or import existing Telegram credentials before starting the MCP server."""

import argparse
import asyncio
from contextlib import ExitStack
import os
from pathlib import Path
import sys

from .install_guard import (
    UnsafeInstallationError,
    _project_root_declares_distribution_name,
    assert_safe_distribution,
)
from .migrate import _verified_profiles, plan
from .migration_sources import API_KEYS, SESSION_KEY, STORED
from .session_store import (
    ProfileMissing,
    State,
    StoreError,
    lock_authorization,
    lock_file,
    lock_profile_writes,
    read_profile,
    resolve_helper,
    valid_name,
    verify_authorization,
)


def inherited_settings() -> tuple[tuple[str, ...], dict[str, str]]:
    selected = os.environ.get(STORED, "").strip()
    explicit = (
        tuple(valid_name(label.strip()) for label in selected.split(",")) if selected else ()
    )
    if len(explicit) != len(set(explicit)):
        raise StoreError("Stored profile names must be distinct")
    settings = {key: os.environ[key] for key in API_KEYS if os.environ.get(key)}
    labels: set[str] = set()
    for key, value in os.environ.items():
        match = SESSION_KEY.fullmatch(key)
        if not value:
            continue
        if not match:
            if key.startswith(("TELEGRAM_SESSION_STRING_", "TELEGRAM_SESSION_NAME_")):
                raise StoreError(
                    "Unsupported legacy account label. Run telegram-mcp-migrate --help."
                )
            continue
        label = valid_name((match[2] or "default").lower())
        if not explicit or label in explicit:
            settings[key] = value
            labels.add(label)
    paths = explicit or tuple(sorted(labels)) or ("default",)
    settings[STORED] = ",".join(paths)
    return paths, settings


async def migrate_inherited(state: State) -> tuple[str, ...]:
    labels, settings = inherited_settings()
    missing = set()
    for label in labels:
        try:
            read_profile(state, label)
        except ProfileMissing:
            missing.add(label)
    if not missing:
        return labels
    # An already usable encrypted profile wins for its label. Inherited values
    # remain in the launcher's environment until the explicit migrator cleans it.
    sources = {
        key: value
        for key, value in settings.items()
        if (
            key in API_KEYS
            or key == STORED
            or (
                (match := SESSION_KEY.fullmatch(key)) is not None
                and (match[2] or "default").lower() in missing
            )
        )
    }
    for label in missing:
        if not any(
            (match := SESSION_KEY.fullmatch(key)) is not None
            and (match[2] or "default").lower() == label
            for key in sources
        ):
            raise StoreError(
                "Encrypted Telegram profile is missing. Run telegram-mcp-migrate --help "
                "or telegram-mcp-generate-session --qr."
            )
    migration = plan([], {}, Path.cwd(), inherited=sources)
    with lock_profile_writes(state), ExitStack() as locks:
        await _verified_profiles(state, migration, locks, create_only=True)
    print("Migrated existing Telegram logins into encrypted profiles.", file=sys.stderr)
    return labels


async def doctor() -> int:
    labels, settings = inherited_settings()
    state = State.discover()
    try:
        resolve_helper(state, download=False)
    except StoreError as error:
        print(str(error))
        if any(SESSION_KEY.fullmatch(key) for key in settings):
            print("Legacy launch settings detected. Start Telegram MCP to migrate them.")
        return 1
    print("encrypt-secrets helper available.")
    for label in labels:
        try:
            profile = read_profile(state, label)
        except ProfileMissing:
            print(f"Encrypted Telegram profile {label!r} is missing.")
            if any(SESSION_KEY.fullmatch(key) for key in settings):
                print(
                    "Legacy launch settings detected. Start Telegram MCP or run telegram-mcp-migrate --help."
                )
            else:
                print("Run telegram-mcp-generate-session --qr to set up an account.")
            return 1
        session = profile.session()
        try:
            with lock_authorization(state, session):
                identity = await verify_authorization(session, profile.api_id, profile.api_hash)
        except StoreError as error:
            if "already in use by this broker" in str(error):
                print(f"Encrypted Telegram profile {label!r} is in use.")
                continue
            raise
        if identity != profile.user_id:
            raise StoreError("Telegram authorization does not match the encrypted profile")
        print(f"Encrypted Telegram profile {label!r} authenticated.")
    return 0


def prepare_launch(*, shared: bool) -> None:
    source = _project_root_declares_distribution_name(Path(__file__).resolve().parents[1])
    if (
        shared
        or not source
        or os.environ.get(STORED, "").strip()
        or os.environ.get("TELEGRAM_REQUIRE_STORED_ACCOUNTS") == "1"
    ):
        labels = asyncio.run(migrate_inherited(State.discover()))
        os.environ[STORED] = ",".join(labels)


def main() -> None:
    argv = sys.argv[1:]
    try:
        assert_safe_distribution()
        if argv == ["--doctor"]:
            raise SystemExit(asyncio.run(doctor()))
        if argv[:2] == ["service", "install"]:
            from .service import install_service

            parser = argparse.ArgumentParser(prog="telegram-mcp service install")
            parser.add_argument(
                "--accounts", default=os.environ.get(STORED, "").strip() or "default"
            )
            install_service(parser.parse_args(argv[2:]).accounts)
            return
        if "-h" in argv or "--help" in argv:
            print(
                "Usage: telegram-mcp\n"
                "       telegram-mcp serve [ALLOWED_ROOT ...]\n"
                "       telegram-mcp --standalone [ALLOWED_ROOT ...]\n"
                "       telegram-mcp service install [--accounts LABEL,LABEL]\n"
                "       telegram-mcp --doctor"
            )
            return

        if "--standalone" in argv:
            os.environ.pop("TELEGRAM_BROKER", None)
            argv.remove("--standalone")
            _run_server(argv, shared=False)
        elif argv[:1] == ["serve"] or any(
            os.environ.get(name) == "1" for name in ("TELEGRAM_MCP_SHARED", "TELEGRAM_BROKER")
        ):
            from .service import socket_listening

            state = State.discover()
            conflict = "Telegram MCP service is already running"
            with lock_file(state, "mcp-http.lock", conflict):
                if socket_listening(state.mcp_socket):
                    raise StoreError(conflict)
                _run_server(argv[1:] if argv[:1] == ["serve"] else argv, shared=True)
        elif argv:
            raise StoreError(
                "Use telegram-mcp --help. Configure allowed roots with serve or --standalone."
            )
        else:
            from .stdio_bridge import run_client

            run_client()
    except (StoreError, UnsafeInstallationError) as error:
        raise SystemExit(str(error)) from None


def _run_server(argv: list[str], *, shared: bool) -> None:
    prepare_launch(shared=shared)
    from .runner import main as run

    run(argv, shared=shared)


if __name__ == "__main__":
    main()
