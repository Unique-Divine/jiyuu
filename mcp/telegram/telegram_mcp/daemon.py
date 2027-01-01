"""Find, start, stop, upgrade, or install the Telegram MCP daemon.

There is one daemon per ``BOKU_HOME``. ``mcp-start.lock`` lets one client at a
time start or upgrade it. The daemon holds ``mcp-http.lock`` until it exits.
"""

import asyncio
from collections.abc import Callable, Collection, Coroutine
from contextlib import ExitStack, suppress
from dataclasses import dataclass, replace
from functools import wraps
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
from tempfile import NamedTemporaryFile
import time
from typing import Any

import httpx

from .client_identity import CONNECTION_SETTINGS
from .migrate import inherited_settings, migrate_inherited
from .migration_sources import STORED
from .server_info import current_identity
from .session_store import (
    LOGIN_REQUIRED_EXIT,
    State,
    StoreError,
    container_command,
    lock_file,
    logs_command,
    shell_command,
    valid_name,
)
from .update_check import is_newer

UNIT = "telegram-mcp.service"
START_TIMEOUT = 45.0
STOP_TIMEOUT = 60.0
POLL = 0.05
WAITING = "Waiting for the Telegram MCP daemon to finish starting..."

# The longest path that fits in a Unix socket address.
SOCKET_PATH_LIMIT = 103 if sys.platform == "darwin" else 107

# A detached daemon serves every agent, so it takes only these settings from
# the client that starts it. PATH finds encrypt-secrets. The proxy and
# certificate settings let it fetch that helper and check PyPI.
DAEMON_ENVIRONMENT = {
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "LANG",
    "LC_ALL",
    "TZ",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "BOKU_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "JIYUU_MCP_NO_UPDATE_CHECK",
}


@dataclass(frozen=True)
class Status:
    pid: int
    draining: bool = False
    # The rest is unknown for a release before 3.1.0, which has no /health.
    version: str | None = None
    accounts: tuple[str, ...] | None = None
    invocation: str | None = None
    connection_settings: tuple[str, ...] = ()
    answers: bool = True

    @property
    def outdated(self) -> bool:
        return self.version is None or is_newer(current_identity().version, self.version)


@dataclass(frozen=True)
class Unit:
    """The installed systemd user unit."""

    state: str
    invocation: str

    def runs(self, daemon: Status) -> bool:
        if daemon.invocation is not None:
            return daemon.invocation == self.invocation
        return daemon.version is None and self.state == "active"


class NotAnswering(StoreError):
    """The daemon accepts connections but does not answer them."""


def http_client(path: Path) -> httpx.AsyncClient:
    # A reused connection can close just as a request goes out, which would
    # leave the outcome of a tool call unknown. Open one per request instead.
    limits = httpx.Limits(max_connections=None, max_keepalive_connections=0)
    return httpx.AsyncClient(
        transport=httpx.AsyncHTTPTransport(uds=os.fspath(path), limits=limits),
        base_url="http://localhost",
        trust_env=False,
        timeout=5,
    )


def check_socket(path: Path) -> bool:
    """Report whether a private socket owned by this user is at ``path``."""
    if (length := len(os.fsencode(path))) > SOCKET_PATH_LIMIT:
        raise StoreError(
            f"BOKU_HOME is too long. The Telegram MCP socket path has {length} bytes, and this "
            f"system allows {SOCKET_PATH_LIMIT}. Set BOKU_HOME to a shorter path."
        )
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return False
    if (
        not stat.S_ISSOCK(metadata.st_mode)
        or metadata.st_uid != os.getuid()
        or stat.S_IMODE(metadata.st_mode) != 0o600
    ):
        raise StoreError("Telegram MCP socket must be private and owned by this user")
    return True


def _peer_pid(connection: socket.socket) -> int:
    """The process at the other end. 0 if it is in a container that hides its PID."""
    if sys.platform == "darwin":
        # SOL_LOCAL and LOCAL_PEERPID, which the socket module doesn't name.
        return struct.unpack("i", connection.getsockopt(0, 2, 4))[0]
    return struct.unpack("3i", connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]


def listener_pid(path: Path) -> int | None:
    """The process that listens on the socket, or None when nothing does."""
    if not check_socket(path):
        return None
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(1)
        try:
            client.connect(os.fspath(path))
        except (FileNotFoundError, ConnectionRefusedError):
            return None
        except (TimeoutError, BlockingIOError):
            raise NotAnswering("The Telegram MCP daemon is not accepting connections") from None
        return _peer_pid(client)


def _queue_is_full(path: Path) -> bool:
    try:
        listener_pid(path)
    except NotAnswering:
        return True
    return False


def _parse_status(body: dict[str, Any], pid: int, draining: bool = False) -> Status:
    return Status(
        pid=pid,
        draining=draining,
        version=body["version"],
        accounts=tuple(body["accounts"]),
        invocation=body["invocationId"],
        connection_settings=tuple(body["connectionSettings"]),
    )


def _last_daemon(state: State) -> Status | None:
    """The latest daemon, which may have crashed or hung since. `stop` forgets it."""
    try:
        body = json.loads(state.last_daemon.read_text())
        return _parse_status(body, body["pid"])
    except (OSError, ValueError, KeyError, TypeError):
        return None


async def status(state: State, deadline: float | None = None) -> Status | None:
    """Ask the daemon about itself. None means that nothing is listening."""
    if deadline is None:
        deadline = time.monotonic() + 5
    while check_socket(state.mcp_socket):
        try:
            async with (
                http_client(state.mcp_socket) as client,
                client.stream("GET", "/health") as response,
            ):
                # Not the PID in the answer, which can be from another PID namespace.
                pid = _peer_pid(response.extensions["network_stream"].get_extra_info("socket"))
                await response.aread()
        except httpx.TransportError as error:
            if not isinstance(error, httpx.TimeoutException) and not _queue_is_full(
                state.mcp_socket
            ):
                # Refused, or closed while it was stopping.
                return None
            if time.monotonic() >= deadline:
                raise NotAnswering(
                    f"The Telegram MCP daemon is not responding. "
                    f"Ask the user to run: {shell_command('restart')}"
                ) from None
            await asyncio.sleep(POLL)
            continue
        if response.status_code == 404:
            return Status(pid=pid)
        try:
            body = response.raise_for_status().json()
            return _parse_status(body, pid, body["draining"])
        except (httpx.HTTPStatusError, ValueError, KeyError, TypeError):
            raise StoreError("The Telegram MCP socket gave an unexpected answer") from None
    return None


def _unit_path() -> Path:
    config = os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config"
    return Path(config) / "systemd" / "user" / UNIT


def _systemctl(
    *args: str, timeout: float = 15, capture: bool = False
) -> subprocess.CompletedProcess[str]:
    # MCP clients often pass a minimal environment without the user bus.
    runtime = os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"
    bus = os.environ.get("DBUS_SESSION_BUS_ADDRESS") or f"unix:path={runtime}/bus"
    return subprocess.run(
        ["systemctl", "--user", *args],
        env={**os.environ, "XDG_RUNTIME_DIR": runtime, "DBUS_SESSION_BUS_ADDRESS": bus},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE if capture else subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=timeout,
    )


def find_unit(state: State) -> Unit | None:
    """Read the installed user unit. None if there is none for this ``BOKU_HOME``."""
    if sys.platform != "linux":
        return None
    properties: dict[str, str] = {}
    try:
        shown = _systemctl(
            "show",
            "--property=LoadState,ActiveState,InvocationID,Environment",
            UNIT,
            timeout=5,
            capture=True,
        )
        for line in shown.stdout.splitlines():
            key, _, value = line.partition("=")
            properties[key] = value
    except (OSError, subprocess.SubprocessError):
        pass
    if not properties.get("LoadState"):
        if _unit_path().exists():
            raise StoreError(
                f"The {UNIT} user unit is installed, but systemd did not answer. "
                f"Ask the user to run: systemctl --user status {UNIT}"
            )
        return None
    if properties["LoadState"] == "not-found":
        return None
    # systemd prints the unit's own variables, quoted like a shell would.
    try:
        variables = shlex.split(properties.get("Environment", ""))
    except ValueError:
        variables = []
    environment = dict(item.partition("=")[::2] for item in variables)
    home = Path(environment.get("BOKU_HOME") or Path.home() / ".boku")
    if home.resolve() != state.tool.parent.resolve():
        return None
    return Unit(properties.get("ActiveState", ""), properties.get("InvocationID", ""))


def _run_unit(action: str) -> None:
    try:
        result = _systemctl(action, UNIT, timeout=STOP_TIMEOUT)
    except (OSError, subprocess.SubprocessError):
        result = None
    if result is None or result.returncode != 0:
        raise StoreError(f"Could not {action} {UNIT}. See journalctl --user -u {UNIT}")


def _start_detached(state: State, accounts: tuple[str, ...]) -> subprocess.Popen:
    environment = {
        key: value
        for key, value in os.environ.items()
        if key.upper() in DAEMON_ENVIRONMENT or key.startswith(CONNECTION_SETTINGS)
    }
    environment[STORED] = ",".join(accounts)
    fd = os.open(
        state.tool / "logs" / "service.log",
        os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK,
        0o600,
    )
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise StoreError("Telegram MCP daemon log must be private")
        # The daemon holds the login, so an agent's folder must not supply its
        # modules. PYTHONPATH is not in the environment, and the only folder
        # that -m adds to sys.path is this private one.
        return subprocess.Popen(
            [sys.executable, "-m", "telegram_mcp.entrypoint", "serve"],
            cwd=state.tool / "run",
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=fd,
            stderr=fd,
            start_new_session=True,
        )
    finally:
        os.close(fd)


def _log_hint(state: State, unit: Unit | None) -> str:
    if container_command():
        return "See docker compose logs"
    log = state.tool / "logs" / "service.log"
    return f"See journalctl --user -u {UNIT}" if unit else f"See {log}"


def _is_free(state: State, lock: str) -> bool:
    try:
        with lock_file(state, lock, "busy"):
            return True
    except StoreError:
        return False


def _is_stopped(state: State) -> bool:
    """Whether no daemon process is running, from startup until it exits."""
    return _is_free(state, "mcp-http.lock")


def _is_starting(state: State) -> bool:
    """Whether a client or a daemon is on the way to opening the socket."""
    return not (_is_free(state, "mcp-start.lock") and _is_stopped(state))


async def _hold_start_lock(held: ExitStack, state: State, deadline: float) -> None:
    conflict = "Timed out waiting for another client to start the Telegram MCP daemon"
    while True:
        try:
            held.enter_context(lock_file(state, "mcp-start.lock", conflict))
            return
        except StoreError:
            if time.monotonic() >= deadline:
                raise
        await asyncio.sleep(POLL)


def _names(names: Collection[str]) -> str:
    return ", ".join(sorted(names))


def _missing_settings(daemon: Status) -> list[str]:
    """Connection settings the daemon has and a replacement started here would lose."""
    return [name for name in daemon.connection_settings if name not in os.environ]


def _run_elsewhere(state: State, daemon: Status, unit: Unit | None) -> bool:
    """Whether a service manager other than ``telegram-mcp.service`` runs the daemon."""
    if unit is not None and unit.runs(daemon):
        return False
    if container_command():
        return True
    # A detached daemon never has an invocation ID and never runs the broker.
    return daemon.invocation is not None or listener_pid(state.socket) == daemon.pid


def _outdated_notice(state: State, daemon: Status, unit: Unit | None) -> str:
    notice = (
        f"The running Telegram MCP daemon ({daemon.version or 'before 3.1.0'}) is older than "
        f"this client ({current_identity().version}). "
    )
    if _run_elsewhere(state, daemon, unit):
        return notice + (
            "Another service manager runs it. Ask the user to upgrade and restart it there."
        )
    if unit is not None and unit.runs(daemon):
        return notice + (
            f"Ask the user to upgrade the package that {UNIT} runs, and then to run this once "
            f"in a terminal: {shell_command('restart')}"
        )
    if missing := _missing_settings(daemon):
        return notice + (
            f"It uses {_names(missing)}, which this client does not have. Ask the user to add "
            "that to this client's configuration and reconnect."
        )
    return notice + f"Ask the user to run this once in a terminal: {shell_command('restart')}"


async def connect_or_start(
    state: State,
    deadline: float,
    before: Status | None = None,
    *,
    stopped: Status | None = None,
    locked: bool = False,
) -> tuple[Status, str | None]:
    """Return a daemon this client can use, starting or upgrading it if needed.

    ``before`` is the daemon the client used until now. ``stopped`` is the one that
    `restart` ended, which holds the start lock (``locked``). The second value tells
    the user how to replace an older daemon that the client may not upgrade.
    """
    running = await status(state, deadline)
    if running is not None and not running.draining and not running.outdated:
        return running, None
    if container_command():
        return await _wait_for_container(state, deadline), None

    with ExitStack() as held:
        if not locked:
            await _hold_start_lock(held, state, deadline)
        # systemd can bring back the same old package. Remember that process,
        # so that each new client doesn't restart it again.
        kept = state.tool / "run" / "unit-kept-pid"
        drained = stopped
        process: subprocess.Popen | None = None
        unit: Unit | None = None
        started: float | None = None
        elsewhere = False
        while time.monotonic() < deadline:
            running = await status(state, deadline)
            if running is not None:
                if running.draining:
                    await asyncio.sleep(POLL)
                    continue
                if not running.outdated:
                    return running, None
                unit = find_unit(state)
                if drained is not None and drained.pid != running.pid:
                    kept.write_text(str(running.pid))
                managed = unit is not None and unit.runs(running)
                if (
                    running.version is None
                    or _run_elsewhere(state, running, unit)
                    or (not managed and _missing_settings(running))
                    or (kept.exists() and kept.read_text() == str(running.pid))
                ):
                    return running, _outdated_notice(state, running, unit)
                if not await _drain(state):
                    return running, (
                        f"The running Telegram MCP daemon ({running.version}) is older than this "
                        f"client ({current_identity().version}). It is busy with a call. A new "
                        "client replaces it when it is idle."
                    )
                drained = running
            elif _is_stopped(state):
                if started is None:
                    unit = find_unit(state)
                    if unit is not None and unit.state in ("active", "deactivating"):
                        # The old process is still exiting. Starting the unit
                        # would do nothing until systemd has noticed the exit.
                        await asyncio.sleep(0.2)
                        continue
                    last = _last_daemon(state)
                    elsewhere = unit is None and last is not None and last.invocation is not None
                    if elsewhere:
                        # Another service manager may be about to restart its daemon.
                        # Let go of the lock meanwhile, so that `stop` can hand over.
                        held.close()
                        await asyncio.sleep(0.2)
                        if not locked:
                            await _hold_start_lock(held, state, deadline)
                        continue
                    state.start_error.unlink(missing_ok=True)
                    if unit is not None:
                        _run_unit("start")
                    else:
                        process = await _replace(state, drained or last or before)
                    started = time.monotonic()
                elif state.start_error.exists():
                    raise StoreError(state.start_error.read_text())
                elif process is not None and process.poll() is not None:
                    raise StoreError(
                        "The Telegram MCP daemon exited before it opened its socket. "
                        + _log_hint(state, None)
                    )
                elif unit is not None and time.monotonic() - started > 1:
                    unit = find_unit(state) or unit
                    if unit.state in ("failed", "inactive"):
                        raise StoreError(
                            f"{UNIT} stopped while starting. {_log_hint(state, unit)}"
                        )
                    started = time.monotonic()
            await asyncio.sleep(POLL)
        if elsewhere:
            failed = state.start_error.read_text() if state.start_error.exists() else ""
            raise StoreError(
                "Another service manager ran the Telegram MCP daemon, and it did not come back. "
                "Ask the user to start it there. If clients should start the daemon from now on, "
                f"ask them to run this once in a terminal: {shell_command('stop')}"
                + (f"\nIts last start failed: {failed}" if failed else "")
            )
        raise StoreError(
            "Timed out waiting for the Telegram MCP daemon. It may still be connecting to "
            f"Telegram. {_log_hint(state, unit)}"
        )


async def _wait_for_container(state: State, deadline: float) -> Status:
    """Wait for docker/serve.py to start the daemon, or report why it did not start."""
    while time.monotonic() < deadline:
        running = await status(state, deadline)
        if running is not None and not running.draining:
            return running
        if running is None and _is_stopped(state) and state.start_error.exists():
            raise StoreError(state.start_error.read_text())
        await asyncio.sleep(POLL)
    raise StoreError(f"Timed out waiting for the container's daemon. {_log_hint(state, None)}")


async def _replace(state: State, old: Status | None) -> subprocess.Popen:
    """Start a detached daemon with the accounts of the one it replaces."""
    if old is not None and (missing := _missing_settings(old)):
        raise StoreError(
            f"The Telegram MCP daemon stopped. It used {_names(missing)}, which this client "
            "does not have, so this client did not start it again. Ask the user to add that to "
            "this client's configuration, or to connect a client that has it. If it is no longer "
            f"needed, ask them to run: {shell_command('stop')}, and then to reconnect this MCP "
            "server."
        )
    accounts = (old.accounts if old is not None else None) or ()
    return _start_detached(state, await migrate_inherited(state, accounts))


async def _drain(state: State) -> bool:
    """Ask the daemon to exit. It refuses while a tool call is running."""
    try:
        async with http_client(state.mcp_socket) as client:
            response = await client.post("/drain")
            return bool(response.raise_for_status().json()["draining"])
    except (httpx.HTTPStatusError, ValueError, KeyError):
        raise StoreError("The older Telegram MCP daemon refused to stop for an upgrade") from None
    except httpx.TransportError:
        # It stopped or is busy. The next status check tells which.
        return True


def _describe(running: Status) -> str:
    accounts = "" if running.accounts is None else f", accounts {', '.join(running.accounts)}"
    version = running.version or "(before 3.1.0)"
    return f"Telegram MCP daemon {version} is running (PID {running.pid}{accounts})."


def _show_history(state: State) -> None:
    print(f"Call history: {state.tool / 'logs'}")
    print(f"Read it with: {logs_command()}")


async def show(state: State) -> int:
    running = await status(state)
    if running is None and _is_starting(state):
        print("The Telegram MCP daemon is starting.")
        return 1
    if running is None:
        starts = "" if container_command() else " It starts when an MCP client connects."
        print(f"The Telegram MCP daemon is not running.{starts}")
        print(f"Log: {_log_hint(state, find_unit(state)).removeprefix('See ')}")
        _show_history(state)
        if state.start_error.exists():
            print(f"Its last start failed: {state.start_error.read_text()}")
        return 1
    unit = find_unit(state)
    if unit is not None and not unit.runs(running):
        unit = None
    print(_describe(running))
    if unit:
        print(f"Started by {UNIT}.")
    elif _run_elsewhere(state, running, unit):
        print("Started by another service manager.")
    else:
        print("Started by an MCP client or a terminal.")
    print(f"Socket: {state.mcp_socket}")
    print(f"Log: {_log_hint(state, unit).removeprefix('See ')}")
    _show_history(state)
    if running.outdated:
        print(_outdated_notice(state, running, unit))
    return 0


def _holds_daemon_lock(state: State, pid: int) -> bool:
    """Whether /proc shows that the process has the daemon's lock file open."""
    lock = state.tool / "run" / "mcp-http.lock"
    try:
        for descriptor in Path(f"/proc/{pid}/fd").iterdir():
            with suppress(OSError):
                if descriptor.samefile(lock):
                    return True
    except OSError:
        pass
    return False


async def _inspect(state: State) -> Status | None:
    """Like status(), but a daemon that no longer answers still has a PID."""
    try:
        return await status(state)
    except NotAnswering:
        last = _last_daemon(state)
        try:
            pid = listener_pid(state.mcp_socket)
        except NotAnswering:
            # Its queue of connections is full, so the socket can't tell the PID.
            if last is None:
                raise
            if not _holds_daemon_lock(state, last.pid):
                raise StoreError(
                    "The Telegram MCP daemon does not accept connections. Its PID is probably "
                    f"{last.pid}. Check that, and then end it with: kill -9 {last.pid}"
                ) from None
            pid = last.pid
        if pid is None:
            return None
        if last is None or last.pid != pid:
            return Status(pid, answers=False)
        return replace(last, answers=False)


def _holding_start_lock(
    command: Callable[[State], Coroutine[Any, Any, int]],
) -> Callable[[State], Coroutine[Any, Any, int]]:
    """Keep clients from starting a daemon while the command replaces it."""

    @wraps(command)
    async def run(state: State) -> int:
        with ExitStack() as held:
            if not _is_free(state, "mcp-start.lock"):
                print(WAITING, flush=True)
            await _hold_start_lock(held, state, time.monotonic() + START_TIMEOUT)
            return await command(state)

    return run


async def _find_running(state: State) -> Status | None:
    """The daemon to stop, after waiting for one that is still starting."""
    deadline = time.monotonic() + START_TIMEOUT
    waiting = False
    while (running := await _inspect(state)) is None and not _is_stopped(state):
        if time.monotonic() >= deadline:
            raise StoreError("Timed out waiting for the Telegram MCP daemon to finish starting")
        if not waiting:
            print(WAITING, flush=True)
            waiting = True
        await asyncio.sleep(POLL)
    return running


async def _terminate(state: State, running: Status) -> None:
    """Stop the process, which first finishes its calls. Kill it only if it hangs."""
    if running.pid <= 0:
        # os.kill(0) would signal this process and its group.
        raise StoreError("The Telegram MCP daemon runs in a container. Stop it from there.")
    with suppress(ProcessLookupError):
        os.kill(running.pid, signal.SIGTERM)
    deadline = time.monotonic() + STOP_TIMEOUT
    misses = 0 if running.answers else 1
    while not _is_stopped(state):
        current = await _inspect(state)
        if current is not None and current.pid != running.pid:
            return
        misses = misses + 1 if current is not None and not current.answers else 0
        if misses == 2:
            print(f"The daemon (PID {running.pid}) does not answer. Killing it.", flush=True)
            with suppress(ProcessLookupError):
                os.kill(running.pid, signal.SIGKILL)
        if time.monotonic() >= deadline:
            raise StoreError(f"The Telegram MCP daemon (PID {running.pid}) did not stop")
        await asyncio.sleep(POLL)


def _refuse_elsewhere(state: State, daemon: Status, unit: Unit | None) -> None:
    if _run_elsewhere(state, daemon, unit):
        if container_command():
            raise StoreError("Docker would start it again. On the host, run: docker compose stop")
        raise StoreError(
            f"Another service manager runs the Telegram MCP daemon (PID {daemon.pid}). "
            "Stop or restart it there."
        )


@_holding_start_lock
async def stop(state: State) -> int:
    running = await _find_running(state)
    if running is None:
        state.last_daemon.unlink(missing_ok=True)
        print("The Telegram MCP daemon is not running.")
        return 0
    unit = find_unit(state)
    _refuse_elsewhere(state, running, unit)
    managed = unit is not None and unit.runs(running)
    if not managed or not running.answers:
        await _terminate(state, running)
    if managed:
        _run_unit("stop")
    state.last_daemon.unlink(missing_ok=True)
    print(
        "Stopped the Telegram MCP daemon. "
        "Agents that are still connected start it again on their next request."
    )
    return 0


@_holding_start_lock
async def restart(state: State) -> int:
    running = await _find_running(state)
    unit = find_unit(state)
    if running is not None and container_command():
        # The container ends with its daemon, and its restart policy starts both.
        print("Restarting the container. This disconnects its MCP clients.", flush=True)
    elif running is not None:
        _refuse_elsewhere(state, running, unit)
    if unit is not None and (running is None or unit.runs(running)):
        if running is not None and not running.answers:
            await _terminate(state, running)
        state.start_error.unlink(missing_ok=True)
        _run_unit("restart")
    elif running is not None:
        await _terminate(state, running)
        if missing := _missing_settings(running):
            # Starting it from here would connect without the user's proxy.
            print(
                f"Stopped the daemon. It used {_names(missing)} from an MCP client's "
                "configuration. Connect that client to start it again."
            )
            return 0
    requested, _ = inherited_settings()
    old = running or _last_daemon(state)
    if old is not None and requested:
        old = replace(old, accounts=requested)
    running, notice = await connect_or_start(
        state, time.monotonic() + START_TIMEOUT, stopped=old, locked=True
    )
    print(notice or _describe(running))
    return 0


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
    if shutil.which("systemctl") is None:
        raise StoreError("systemctl is required to install the Telegram MCP user unit")
    # The ':' exec prefix disables systemd's environment variable expansion.
    unit = f"""[Unit]
Description=Telegram MCP daemon

[Service]
ExecStart=:{_unit_quote(str(executable))} serve
Environment={_unit_quote(f"BOKU_HOME={State.base_dir()}")}
Environment=TELEGRAM_STORED_ACCOUNTS={",".join(labels)}
UMask=0077
Restart=on-failure
RestartPreventExitStatus={LOGIN_REQUIRED_EXIT}
TimeoutStopSec=45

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
            _systemctl(*args).check_returncode()
        except (OSError, subprocess.SubprocessError):
            raise StoreError(
                f"Telegram MCP unit written to {path}, but systemctl {args[0]} failed"
            ) from None
    print(f"Enabled {UNIT} at {path}")
