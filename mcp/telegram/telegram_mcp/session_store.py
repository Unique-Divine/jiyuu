"""Encrypted Telegram MCP profile storage and a host-local authorization lock."""

import argparse
import asyncio
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
from importlib import import_module
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys

from telethon import TelegramClient
from telethon.sessions import StringSession
from telethon.sessions.abstract import Session

MAX_PROFILE_BYTES = 4096
CUSTODY_ID = 8274304175
NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,47}")


class StoreError(Exception):
    """A safe diagnostic that can be shown without credential values."""


class ProfileMissing(StoreError):
    """The helper confirmed that there is no entry for this label."""


def valid_name(name: str) -> str:
    if NAME.fullmatch(name) is None:
        raise StoreError("Invalid stored profile name")
    return name


def _state_dir(path: Path, *, private: bool = True) -> Path:
    path.mkdir(mode=0o700, exist_ok=True)
    metadata = path.lstat()
    forbidden = 0o077 if private else 0o022
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or metadata.st_uid != os.getuid()
        or stat.S_IMODE(metadata.st_mode) & forbidden
    ):
        requirement = "private" if private else "writable only by its owner"
        raise StoreError(
            f"Telegram MCP state directory must be {requirement} and owned by this user"
        )
    return path


@dataclass(frozen=True)
class State:
    tool: Path

    @classmethod
    def discover(cls) -> "State":
        override = os.environ.get("BOKU_HOME")
        base = Path(override) if override else Path.home() / ".boku"
        if not base.is_absolute():
            raise StoreError("BOKU_HOME must be an absolute path")
        # Older call-history writers may have created these parents as 0755.
        _state_dir(base, private=False)
        tool = _state_dir(base / "telegram-mcp", private=False)
        for name in ("secrets", "logs", "run"):
            _state_dir(tool / name)
        return cls(tool)

    @property
    def socket(self) -> Path:
        return self.tool / "run" / "broker-v1.sock"


@dataclass(frozen=True, repr=False)
class Profile:
    api_id: int
    api_hash: str
    session_string: str
    user_id: int

    @classmethod
    def parse(cls, data: bytes) -> "Profile":
        if not data or len(data) > MAX_PROFILE_BYTES:
            raise StoreError("Invalid encrypted profile payload")
        try:
            body = json.loads(data)
            if not isinstance(body, dict):
                raise ValueError
            api_id = body.get("apiId")
            api_hash = body.get("apiHash")
            session_string = body.get("sessionString")
            user_id = body.get("userId")
            if (
                type(api_id) is not int
                or not 0 < api_id < 2**31
                or not isinstance(api_hash, str)
                or re.fullmatch(r"[a-fA-F0-9]{32}", api_hash) is None
                or not isinstance(session_string, str)
                or type(user_id) is not int
                or not 0 < user_id < 2**63
                or user_id == CUSTODY_ID
            ):
                raise ValueError
            if self_key := StringSession(session_string).auth_key:
                if len(self_key.key) == 256:
                    return cls(api_id, api_hash, session_string, user_id)
        except Exception:
            pass
        raise StoreError("Invalid encrypted Telegram MCP profile")

    def encoded(self) -> bytes:
        return json.dumps(
            {
                "apiId": self.api_id,
                "apiHash": self.api_hash,
                "sessionString": self.session_string,
                "userId": self.user_id,
            },
            separators=(",", ":"),
        ).encode()

    def session(self) -> StringSession:
        return StringSession(self.session_string)


def validate_identity(user: object, expected: int) -> None:
    if (
        getattr(user, "id", None) != expected
        or getattr(user, "bot", True)
        or expected == CUSTODY_ID
    ):
        raise StoreError("Telegram authorization does not match the approved human profile")


def bundled_helper() -> Path | None:
    try:
        module = import_module("uniquedivine_encrypt_secrets")
    except ModuleNotFoundError as exc:
        if exc.name == "uniquedivine_encrypt_secrets":
            return None
        raise
    return Path(module.binary_path())


def _helper(state: State, operation: str, name: str, data: bytes = b"") -> bytes:
    helper = bundled_helper() or shutil.which("encrypt-secrets")
    if helper is None:
        raise StoreError("Install encrypt-secrets when running from a source checkout")
    try:
        result = subprocess.run(
            [
                helper,
                "--store",
                os.fspath(state.tool / "secrets"),
                operation,
                f"telegram-{valid_name(name)}",
            ],
            input=data,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=15,
            check=False,
            env={},
        )
    except (OSError, subprocess.SubprocessError):
        raise StoreError("Encrypted profile operation failed") from None
    if result.returncode != 0:
        if (
            operation == "get"
            and result.stderr == b"encrypt-secrets: encrypted entry does not exist\n"
        ):
            raise ProfileMissing("Encrypted Telegram MCP profile does not exist")
        raise StoreError("Encrypted profile operation failed")
    return result.stdout


def read_profile(state: State, name: str) -> Profile:
    return Profile.parse(_helper(state, "get", name))


def lock_authorization(state: State, session: Session):
    """Prevent use of the same saved authorization by another local broker."""
    key = session.auth_key
    if key is None or not key.key or len(key.key) != 256:
        raise StoreError("Telegram profile has no authorization")
    digest = hashlib.sha256(key.key).hexdigest()
    return lock_file(
        state,
        f"authorization-{digest}.lock",
        "Telegram authorization is already in use by this broker",
    )


@contextmanager
def lock_file(state: State, filename: str, conflict: str):
    import fcntl

    path = state.tool / "run" / filename
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        info = os.fstat(fd)
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != os.getuid()
            or stat.S_IMODE(info.st_mode) & 0o077
        ):
            raise StoreError("Telegram authorization lock is not private")
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise StoreError(conflict) from None
        yield
    finally:
        os.close(fd)


async def verify_authorization(session: StringSession, api_id: int, api_hash: str) -> int:
    # Keep transport diagnostics out of migration and import output.
    import logging

    logger = logging.Logger("telegram-profile-verification")
    logger.addHandler(logging.NullHandler())
    client = TelegramClient(
        session, api_id, api_hash, request_retries=0, flood_sleep_threshold=0, base_logger=logger
    )

    async def check() -> int:
        await client.connect()
        user = await client.get_me()
        user_id = getattr(user, "id", None)
        if type(user_id) is not int or not 0 < user_id < 2**63:
            raise StoreError("Telegram user identity could not be verified")
        validate_identity(user, user_id)
        return user_id

    try:
        return await asyncio.wait_for(check(), timeout=20)
    except Exception:
        raise StoreError("Telegram authorization could not be verified") from None
    finally:
        try:
            await asyncio.wait_for(client.disconnect(), timeout=5)
        except Exception:
            raise StoreError("Telegram authorization could not disconnect safely") from None


def lock_profile_writes(state: State):
    return lock_file(
        state, "profile-writes.lock", "Another Telegram profile update is in progress"
    )


def write_profile(state: State, name: str, profile: Profile) -> None:
    _helper(state, "put", name, profile.encoded())


async def import_profile(state: State, name: str, profile: Profile) -> None:
    valid_name(name)
    session = profile.session()
    with lock_profile_writes(state), lock_authorization(state, session):
        try:
            existing = read_profile(state, name)
        except ProfileMissing:
            existing = None
        if existing is not None and existing.user_id != profile.user_id:
            raise StoreError(
                "This name belongs to a different Telegram user. Choose another profile name."
            )
        if (
            await verify_authorization(session, profile.api_id, profile.api_hash)
            != profile.user_id
        ):
            raise StoreError("Telegram authorization does not match the approved human profile")
        write_profile(state, name, profile)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Verify an existing Telegram user profile and store it encrypted"
    )
    parser.add_argument("name")
    args = parser.parse_args()
    try:
        if not stat.S_ISFIFO(os.fstat(sys.stdin.fileno()).st_mode):
            raise StoreError("Supply the profile JSON through a private input pipe")
        profile = Profile.parse(sys.stdin.buffer.read(MAX_PROFILE_BYTES + 1))
        asyncio.run(import_profile(State.discover(), args.name, profile))
    except StoreError as error:
        raise SystemExit(str(error)) from None
    except (OSError, asyncio.TimeoutError):
        raise SystemExit("Telegram profile import could not finish") from None
    print("Telegram profile verified and stored")


if __name__ == "__main__":
    main()
