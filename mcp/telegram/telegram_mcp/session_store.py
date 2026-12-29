"""Encrypted Telegram MCP profile storage and a host-local authorization lock."""

import argparse
import asyncio
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlsplit
from urllib.request import urlopen

from telethon import TelegramClient
from telethon.sessions import StringSession
from telethon.sessions.abstract import Session

MAX_PROFILE_BYTES = 4096
CUSTODY_ID = 8274304175
LOGIN_REQUIRED_EXIT = 77
"""The exit status when the user has to log in. docker/serve.py waits on it."""
NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,47}")


class StoreError(Exception):
    """A safe diagnostic that can be shown without credential values."""


class ProfileMissing(StoreError):
    """The helper confirmed that there is no entry for this label."""


class AuthorizationInUse(StoreError):
    """Another process on this machine holds the lock on the login."""


class LoginRequired(StoreError):
    """The user has to sign in to Telegram again."""


RETRY_LATER_EXIT = 75
"""The exit status for TelegramUnavailable (EX_TEMPFAIL). An immediate restart can't help."""


class TelegramUnavailable(StoreError):
    """Telegram did not check the login now, which says nothing about the login."""

    def __init__(self, reason: str, seconds: int = 0):
        self.seconds = seconds
        super().__init__(
            f"Telegram asks for a wait of {seconds} seconds before it checks this login again. "
            "Retry after that."
            if seconds
            else f"Telegram is unavailable ({reason}). Retry later."
        )


def container_command() -> str | None:
    """How the user runs telegram-mcp in this container. None outside a container.

    The image sets this. In a container, only docker/serve.py starts daemons.
    """
    return os.environ.get("TELEGRAM_MCP_COMMAND")


def drop_old_logins() -> list[str]:
    """Remove the login settings of the old image, and name the ones that had a value."""
    names = sorted(name for name in os.environ if name.startswith("TELEGRAM_SESSION_"))
    return [name for name in names if os.environ.pop(name)]


def shell_command(*args: str) -> str:
    """The terminal command for a subcommand, which works without an install."""
    if command := container_command():
        return f"{command} {shlex.join(args)}"
    home = os.environ.get("BOKU_HOME")
    prefix = f"BOKU_HOME={shlex.quote(home)} " if home else ""
    return f"{prefix}uvx uniquedivine-telegram-mcp@latest {shlex.join(args)}"


def login_required(
    label: str | None, problem: str = "was revoked or has expired"
) -> LoginRequired:
    account = "for one of the accounts" if label is None else f"for account '{label}'"
    if label is None:
        login = shell_command("login", "--profile", "LABEL").replace("LABEL", "<account>")
    else:
        login = shell_command("login", *(() if label == "default" else ("--profile", label)))
    return LoginRequired(
        f"The Telegram login {account} {problem}. Ask the user to run this in a terminal: {login}"
    )


def valid_name(name: str) -> str:
    if NAME.fullmatch(name) is None:
        raise StoreError("Invalid stored profile name")
    return name


def _state_dir(path: Path, *, private: bool = True) -> Path:
    try:
        path.mkdir(mode=0o700, exist_ok=True)
        metadata = path.lstat()
    except OSError as error:
        raise StoreError(
            f"Telegram MCP cannot use its state directory {path} ({error.strerror}). "
            "Set BOKU_HOME to a folder that this user can write to."
        ) from None
    forbidden = 0o077 if private else 0o022
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or metadata.st_uid != os.getuid()
        or stat.S_IMODE(metadata.st_mode) & forbidden
    ):
        requirement = "private" if private else "writable only by its owner"
        raise StoreError(
            f"Telegram MCP state directory must be {requirement} and owned by this user: {path}"
        )
    return path


@dataclass(frozen=True)
class State:
    tool: Path

    @staticmethod
    def base_dir() -> Path:
        override = os.environ.get("BOKU_HOME")
        base = Path(override) if override else Path.home() / ".boku"
        if not base.is_absolute():
            raise StoreError("BOKU_HOME must be an absolute path")
        return base

    @classmethod
    def discover(cls) -> "State":
        # Older call-history writers may have created these parents as 0755.
        base = _state_dir(cls.base_dir(), private=False)
        tool = _state_dir(base / "telegram-mcp", private=False)
        for name in ("secrets", "logs", "run"):
            _state_dir(tool / name)
        return cls(tool)

    @property
    def socket(self) -> Path:
        return self.tool / "run" / "broker-v1.sock"

    @property
    def mcp_socket(self) -> Path:
        return self.tool / "run" / "mcp.sock"

    @property
    def start_error(self) -> Path:
        """Why the daemon last failed to start, for the client that is waiting."""
        return self.tool / "run" / "start-error"

    @property
    def flood_wait(self) -> Path:
        """The Unix time until which Telegram asked the daemon to wait."""
        return self.tool / "run" / "flood-wait"

    @property
    def last_daemon(self) -> Path:
        """What the latest daemon reports in /health, kept until `telegram-mcp stop`."""
        return self.tool / "run" / "daemon.json"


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


def _supports_create(binary: Path) -> bool:
    try:
        result = subprocess.run([binary, "put", "--help"], capture_output=True, timeout=3, env={})
    except (OSError, subprocess.SubprocessError):
        return False
    return result.returncode == 0 and b"--if-absent" in result.stdout


def resolve_helper(state: State, *, create: bool = False, download: bool = True) -> Path:
    local = shutil.which("encrypt-secrets")
    if local and (not create or _supports_create(Path(local))):
        return Path(local)
    machine = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "x64"}.get(
        platform.machine().lower()
    )
    target = f"{platform.system().lower()}-{machine}"
    manifest = json.loads(Path(__file__).with_name("encrypt-secrets-version.json").read_bytes())
    asset = manifest["assets"].get(target)
    version = manifest["version"]
    if asset is None:
        raise StoreError(
            f"encrypt-secrets is unavailable for {platform.system()} {platform.machine()}"
        )

    cache = state.tool.parent / "encrypt-secrets-cache"
    if download or cache.exists():
        _state_dir(cache)
    path = cache / f"encrypt-secrets-v{version}-{target}"

    def matches(data: bytes) -> bool:
        return len(data) == asset["size"] and hashlib.sha256(data).hexdigest() == asset["sha256"]

    try:
        try:
            info = path.lstat()
        except FileNotFoundError:
            pass
        else:
            if (
                stat.S_ISREG(info.st_mode)
                and info.st_uid == os.getuid()
                and stat.S_IMODE(info.st_mode) == 0o700
                and info.st_size == asset["size"]
                and matches(path.read_bytes())
                and (not create or _supports_create(path))
            ):
                return path
        if not download:
            raise StoreError("encrypt-secrets is not installed. Launch Telegram MCP to fetch it.")
        url = (
            "https://github.com/Unique-Divine/jiyuu/releases/download/"
            f"encrypt-secrets/v{version}/encrypt-secrets-{target}.bin"
        )
        with urlopen(url, timeout=15) as response:
            if urlsplit(response.geturl()).scheme != "https":
                raise StoreError("GitHub redirected the helper download outside HTTPS")
            data = response.read(asset["size"] + 1)
        if not matches(data):
            raise StoreError("Helper checksum does not match the release")
        with TemporaryDirectory(prefix=".download-", dir=cache) as directory:
            candidate = Path(directory) / "encrypt-secrets"
            candidate.write_bytes(data)
            candidate.chmod(0o700)
            if create and not _supports_create(candidate):
                raise StoreError("The pinned encrypt-secrets release does not support migration")
            candidate.replace(path)
    except OSError:
        raise StoreError(f"Could not download or cache encrypt-secrets for {target}") from None
    return path


def _helper(state: State, operation: str, name: str, data: bytes = b"") -> bytes:
    helper = resolve_helper(state, create=operation == "create")
    command = ["put", "--if-absent"] if operation == "create" else [operation]
    try:
        result = subprocess.run(
            [
                os.fspath(helper),
                "--store",
                os.fspath(state.tool / "secrets"),
                *command,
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
            operation == "create"
            and result.stderr == b"encrypt-secrets: encrypted entry already exists\n"
        ):
            return b""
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
    conflict = (
        "Telegram authorization is already in use by another process on this machine, probably "
        "an agent that still runs an older Telegram MCP. Close those agents, or reconnect "
        "Telegram MCP in them, then retry."
    )
    return lock_file(state, f"authorization-{digest}.lock", conflict, error=AuthorizationInUse)


@contextmanager
def lock_file(
    state: State,
    filename: str,
    conflict: str,
    *,
    timeout: float = 0,
    error: type[StoreError] = StoreError,
):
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
        deadline = time.monotonic() + timeout
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise error(conflict) from None
                time.sleep(min(remaining, 0.05))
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


def create_profile(state: State, name: str, profile: Profile) -> None:
    _helper(state, "create", name, profile.encoded())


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
