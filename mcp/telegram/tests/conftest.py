"""Shared pytest setup, including a fake Telegram account for real processes."""

from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import shutil
import signal
import site
import socket
import subprocess
import sys
import time

from mcp import StdioServerParameters
import pytest


@pytest.fixture(autouse=True)
def _private_home(monkeypatch, tmp_path_factory):
    """Keep every test away from the developer's own Telegram login."""
    home = tmp_path_factory.mktemp("h")
    monkeypatch.setenv("HOME", os.fspath(home))
    monkeypatch.setenv("BOKU_HOME", os.fspath(home / "b"))
    for key in list(os.environ):
        if key.startswith("TELEGRAM_"):
            monkeypatch.delenv(key)


@pytest.fixture(autouse=True)
def _clear_request_cooldowns():
    """Keep cooldowns recorded by one test out of the next."""
    from telegram_mcp.request_policy import request_cooldowns

    request_cooldowns.clear()
    yield
    request_cooldowns.clear()


# Files in HOME control the fake, because a daemon ignores its client's
# environment on purpose. FIXTURE_VERSION works for a process started directly.
FAKE_TELEGRAM = """
import asyncio
import atexit
import os
from pathlib import Path
import sys
import time

from telethon import TelegramClient, errors
from telethon.crypto.authkey import AuthKey
from telethon.network import MTProtoSender
from telethon.sessions import StringSession
from telethon.tl.types import User
from telegram_mcp import connection, server_info, session_store

home = Path(os.environ["HOME"])

def linger():
    if "serve" in sys.argv and (home / "linger").exists():
        time.sleep(1.5)

# Runs last, so the daemon process outlives its locks and its socket.
atexit.register(linger)

def note(name, text=None):
    with (home / name).open("a") as log:
        print(os.getpid() if text is None else text, file=log)

async def connect(self):
    note("connects")
    while (home / "hold-start").exists():
        await asyncio.sleep(0.02)
    if (home / "offline").exists():
        raise ConnectionError("fake outage")

async def send(self, request, *args, **kwargs):
    if (home / "revoked").exists():
        raise errors.AuthKeyUnregisteredError(request)

async def disconnected():
    while not (home / "offline").exists():
        await asyncio.sleep(0.02)
    raise ConnectionError("fake outage")

async def get_entity(self, entity):
    return User(id=int(entity), first_name="Peer")

async def send_message(self, entity, message, **kwargs):
    await asyncio.sleep(0.05)
    note("sends", f"{self.api_id}:{message}")

async def get_me(self):
    if (home / "flood").exists():
        note("floods")
        raise errors.FloodWaitError(None, capture=int((home / "flood").read_text()))
    if (home / "hold").exists():
        note("calls")
        while (home / "hold").exists():
            await asyncio.sleep(0.02)
        note("finished")
    return User(id=self.api_id, first_name="Fake")

async def nothing(self, *args, **kwargs):
    return None

async def get_dialogs(self):
    return []

TelegramClient.connect = connect
TelegramClient.get_entity = get_entity
TelegramClient.send_message = send_message
TelegramClient.get_me = get_me
TelegramClient.disconnect = nothing
TelegramClient.get_dialogs = get_dialogs
TelegramClient.is_connected = lambda self: True
TelegramClient.catch_up = nothing
MTProtoSender.send = send
MTProtoSender.disconnected = property(lambda self: disconnected())
# Tests of an outage should not wait for as long as a real call does.
if (home / "offline").exists() or (home / "flood").exists():
    connection.CALL_WAIT_SECONDS = 1.0

def read_profile(state, name):
    try:
        user_id = int((home / "profiles" / name).read_text())
    except FileNotFoundError:
        raise session_store.ProfileMissing("missing") from None
    session = StringSession()
    session.set_dc(2, "192.0.2.1", 443)
    session.auth_key = AuthKey(bytes([user_id % 256]) * 256)
    return session_store.Profile(user_id, "a" * 32, session.save(), user_id)

session_store.read_profile = read_profile
# A frozen daemon never answers, so its tests need not spend 5 seconds on each check.
if (home / "frozen").exists() and sys.orig_argv[-1] in ("stop", "restart", "status"):
    from telegram_mcp import daemon

    real_client, real_status = daemon.http_client, daemon.status

    def http_client(path):
        client = real_client(path)
        client.timeout = 1
        return client

    async def status(state, deadline=None):
        return await real_status(state, deadline or time.monotonic() + 1)

    daemon.http_client, daemon.status = http_client, status
if version := os.environ.get("FIXTURE_VERSION"):
    server_info._identity = server_info.PackageIdentity("fixture", version, "installed")
"""

# Like systemd: starting an active unit does nothing, each start gets a new
# invocation ID, and stopping waits for the process.
FAKE_SYSTEMCTL = """
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

home = Path(os.environ["HOME"])
action = sys.argv[2]
with (home / "systemctl-calls").open("a") as log:
    print(json.dumps(sys.argv[2:]), file=log)
path = home / "unit.json"
if not path.exists():
    if action == "show":
        print("LoadState=not-found")
    raise SystemExit
unit = json.loads(path.read_text())

def active():
    try:
        state = Path(f"/proc/{unit['pid']}/stat").read_text().rpartition(")")[2].split()[0]
    except FileNotFoundError:
        return False
    return state != "Z"

if action == "show":
    print("LoadState=loaded")
    print(f"ActiveState={'active' if active() else 'inactive'}")
    print(f"InvocationID=fixture-unit-{unit['starts']}")
    print("Environment=" + " ".join(f"{k}={v}" for k, v in unit["env"].items()))
if action in ("stop", "restart") and active():
    os.kill(unit["pid"], signal.SIGTERM)
    while active():
        time.sleep(0.05)
if action in ("start", "restart") and not active():
    unit["starts"] += 1
    unit["pid"] = subprocess.Popen(
        [sys.executable, "-m", "telegram_mcp.entrypoint", "serve"],
        env={**os.environ, **unit["env"], "INVOCATION_ID": f"fixture-unit-{unit['starts']}"},
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        start_new_session=True,
    ).pid
    path.write_text(json.dumps(unit))
"""


@dataclass
class Machine:
    """A temporary home where the console scripts talk to a fake Telegram."""

    home: Path
    env: dict[str, str]
    processes: list[subprocess.Popen] = field(default_factory=list)

    @property
    def run(self) -> Path:
        return Path(self.env["BOKU_HOME"]) / "telegram-mcp" / "run"

    @property
    def socket(self) -> Path:
        return self.run / "mcp.sock"

    def console(self, name: str = "telegram-mcp") -> str:
        return str(self.home / "venv" / "bin" / name)

    def params(self, *args: str, name: str = "telegram-mcp", **env: str) -> StdioServerParameters:
        return StdioServerParameters(
            command=self.console(name), args=list(args), env={**self.env, **env}, cwd=self.home
        )

    def command(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [self.console(), *args],
            env={**self.env, **env},
            cwd=self.home,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30,
        )

    def serve(
        self, *args: str, wait: bool = True, stdin: int = subprocess.DEVNULL, **env: str
    ) -> subprocess.Popen:
        process = subprocess.Popen(
            [self.console(), *args],
            env={**self.env, **env},
            cwd=self.home,
            stdin=stdin,
            text=True,
        )
        self.processes.append(process)
        deadline = time.monotonic() + 30
        while wait and not self.listening():
            assert process.poll() is None and time.monotonic() < deadline
            time.sleep(0.05)
        return process

    def listening(self) -> bool:
        # A killed daemon leaves its socket file behind.
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            return client.connect_ex(str(self.socket)) == 0

    def pids(self, name: str) -> list[str]:
        path = self.home / name
        return path.read_text().split() if path.exists() else []

    def systemctl_calls(self) -> list[list[str]]:
        path = self.home / "systemctl-calls"
        lines = path.read_text().splitlines() if path.exists() else []
        return [json.loads(line) for line in lines]

    def freeze(self, pid: int) -> None:
        """Stop the daemon from answering. Commands then give up on it sooner."""
        os.kill(pid, signal.SIGSTOP)
        (self.home / "frozen").touch()

    def install_unit(self, *, runs: subprocess.Popen | None = None, **env: str) -> None:
        """Install the user unit, which already runs ``runs`` as fixture-unit-0."""
        env.setdefault("BOKU_HOME", self.env["BOKU_HOME"])
        pid = 0 if runs is None else runs.pid
        (self.home / "unit.json").write_text(json.dumps({"pid": pid, "starts": 0, "env": env}))

    def add_profile(self, name: str, user_id: int) -> None:
        (self.home / "profiles").mkdir(exist_ok=True)
        (self.home / "profiles" / name).write_text(str(user_id))


@pytest.fixture
def machine(tmp_path_factory):
    # Unix socket paths have a length limit, so keep this directory short.
    home = tmp_path_factory.mktemp("m")
    venv = home / "venv"
    # The daemon ignores PYTHONPATH, so a virtual environment carries the fake.
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", venv], check=True)
    (packages,) = venv.glob("lib/python*/site-packages")
    parents = site.getsitepackages()
    (packages / "parent.pth").write_text(
        "".join(f"import site; site.addsitedir({parent!r})\n" for parent in parents)
    )
    (packages / "sitecustomize.py").write_text(FAKE_TELEGRAM)
    python = venv / "bin" / "python"

    def script(path: Path, code: str, options: str = "") -> None:
        path.write_text(f"#!{python}{options}\n{code}")
        path.chmod(0o700)

    for name, module in (("telegram-mcp", "entrypoint"), ("telegram-mcp-bridge", "client")):
        script(venv / "bin" / name, f"from telegram_mcp.{module} import main\nmain()\n")
    (home / "bin").mkdir()
    script(home / "bin" / "systemctl", FAKE_SYSTEMCTL, " -S")  # It needs no packages.
    result = Machine(
        home,
        {
            "HOME": str(home),
            "BOKU_HOME": str(home / "b"),
            "PATH": str(home / "bin"),
            "JIYUU_MCP_NO_UPDATE_CHECK": "1",
        },
    )
    result.add_profile("default", 123)
    yield result
    # A daemon that waits for the lock must not take over from a killed one.
    shutil.rmtree(home / "profiles")
    for process in result.processes:
        process.kill()
        process.wait()
    # Every daemon records its PID when it connects to the fake Telegram.
    for pid in set(result.pids("connects")):
        try:
            os.kill(int(pid), signal.SIGKILL)
        except ProcessLookupError:
            pass
