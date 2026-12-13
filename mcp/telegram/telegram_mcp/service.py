"""Find, start, or install the local Telegram MCP service."""

import os
from pathlib import Path
import shutil
import socket
import stat
import subprocess
import sys
from tempfile import NamedTemporaryFile
import time

from .session_store import State, StoreError, lock_file, valid_name

UNIT = "telegram-mcp.service"
START_TIMEOUT = 45.0


def socket_listening(path: Path) -> bool:
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return False
    if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.getuid():
        raise StoreError("Telegram MCP service socket path is not safe")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(0.5)
        try:
            client.connect(os.fspath(path))
        except (FileNotFoundError, ConnectionRefusedError):
            return False
    # A bound socket cannot accept connections until the service makes it private.
    if stat.S_IMODE(metadata.st_mode) != 0o600:
        try:
            mode = path.lstat().st_mode
        except FileNotFoundError:
            return False
        if not stat.S_ISSOCK(mode) or stat.S_IMODE(mode) != 0o600:
            raise StoreError("Telegram MCP service socket must be private")
    return True


def _unit_path() -> Path:
    config = os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config"
    return Path(config) / "systemd" / "user" / UNIT


def _systemd_start(deadline: float) -> bool:
    systemctl = shutil.which("systemctl")
    if systemctl is None:
        if _unit_path().exists():
            raise StoreError(
                "Telegram MCP could not start the installed user unit without systemctl"
            )
        return False

    command = [systemctl, "--user"]
    try:
        status = subprocess.run(
            [*command, "show", "--property=LoadState", "--value", UNIT],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=min(5.0, max(0.01, deadline - time.monotonic())),
        )
    except subprocess.TimeoutExpired:
        raise StoreError("Timed out checking for the Telegram MCP user unit") from None
    installed = status.stdout.strip() not in (b"", b"not-found") or _unit_path().exists()
    if not installed:
        return False

    try:
        subprocess.run(
            [*command, "start", UNIT],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=True,
            timeout=max(0.01, deadline - time.monotonic()),
        )
    except (subprocess.SubprocessError, OSError):
        raise StoreError(
            f"Could not start Telegram MCP user unit. See journalctl --user -u {UNIT}"
        ) from None
    return True


def _start_detached(log: Path) -> subprocess.Popen:
    fd = os.open(
        log, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600
    )
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise StoreError("Telegram MCP service log must be private")
        return subprocess.Popen(
            [sys.executable, "-m", "telegram_mcp.entrypoint", "serve"],
            stdin=subprocess.DEVNULL,
            stdout=fd,
            stderr=fd,
            start_new_session=True,
        )
    finally:
        os.close(fd)


def connect_or_start(state: State) -> Path:
    path = state.mcp_socket
    if socket_listening(path):
        return path

    deadline = time.monotonic() + START_TIMEOUT
    with lock_file(
        state,
        "mcp-start.lock",
        "Timed out waiting for Telegram MCP start lock",
        timeout=START_TIMEOUT,
    ):
        if socket_listening(path):
            return path

        log = state.tool / "logs" / "service.log"
        process = None
        if _systemd_start(deadline):
            diagnostic = f"See journalctl --user -u {UNIT}"
        else:
            diagnostic = f"See {log}"
            try:
                process = _start_detached(log)
            except OSError:
                raise StoreError(
                    f"Could not launch detached Telegram MCP service. {diagnostic}"
                ) from None

        while time.monotonic() < deadline:
            if socket_listening(path):
                return path
            if process is not None and process.poll() is not None:
                raise StoreError(
                    f"Telegram MCP service exited before opening its socket. {diagnostic}"
                )
            time.sleep(0.05)
        raise StoreError(f"Timed out waiting for Telegram MCP service socket. {diagnostic}")


def _unit_quote(value: str) -> str:
    if not value.isprintable():
        raise StoreError("Telegram MCP unit paths must contain printable characters")
    escaped = value.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%")
    return f'"{escaped}"'


def install_service(accounts: str) -> None:
    labels = [valid_name(name.strip()) for name in accounts.split(",")]
    if len(labels) != len(set(labels)):
        raise StoreError("Stored profile names must be distinct")
    executable = Path(sys.executable).with_name("telegram-mcp")
    if not executable.is_file():
        raise StoreError("Install the telegram-mcp console script before installing the user unit")
    systemctl = shutil.which("systemctl")
    if systemctl is None:
        raise StoreError("systemctl is required to install the Telegram MCP user unit")
    # The ':' exec prefix disables systemd's environment variable expansion.
    unit = f"""[Unit]
Description=Telegram MCP shared service

[Service]
ExecStart=:{_unit_quote(str(executable))} serve
Environment={_unit_quote(f"BOKU_HOME={State.base_dir()}")}
Environment=TELEGRAM_REQUIRE_STORED_ACCOUNTS=1
Environment=TELEGRAM_STORED_ACCOUNTS={",".join(labels)}
UMask=0077
Restart=on-failure

[Install]
WantedBy=default.target
"""
    path = _unit_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    with NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as file:
        temporary = Path(file.name)
        try:
            file.write(unit)
            file.close()
            temporary.replace(path)
        finally:
            temporary.unlink(missing_ok=True)
    for args in (["daemon-reload"], ["enable", UNIT]):
        try:
            subprocess.run(
                [systemctl, "--user", *args],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=True,
                timeout=15,
            )
        except (OSError, subprocess.SubprocessError):
            raise StoreError(
                f"Telegram MCP unit written to {path}, but systemctl {args[0]} failed"
            ) from None
    print(f"Enabled {UNIT} at {path}")
