"""Shared pytest setup, including a fake Telegram account for real processes."""

from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import shutil
import signal
import site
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
import os
from pathlib import Path

from telethon import TelegramClient
from telethon.crypto.authkey import AuthKey
from telethon.sessions import StringSession
from telethon.tl.types import User
from telegram_mcp import server_info, session_store

home = Path(os.environ["HOME"])

def note(name):
    with (home / name).open("a") as log:
        print(os.getpid(), file=log)

async def connect(self):
    note("connects")
    if (home / "offline").exists():
        raise ConnectionError("fake outage")

async def authorized(self):
    return not (home / "revoked").exists()

async def get_me(self):
    if (home / "slow").exists():
        note("calls")
        await asyncio.sleep(float((home / "slow").read_text()))
        note("finished")
    return User(id=self.api_id, first_name="Fake")

async def nothing(self, *args, **kwargs):
    return None

async def get_dialogs(self):
    return []

TelegramClient.connect = connect
TelegramClient.is_user_authorized = authorized
TelegramClient.get_me = get_me
TelegramClient.disconnect = nothing
TelegramClient.get_dialogs = get_dialogs
TelegramClient.is_connected = lambda self: True
TelegramClient.__call__ = nothing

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
if version := os.environ.get("FIXTURE_VERSION"):
    server_info._identity = server_info.PackageIdentity("fixture", version, "installed")
"""

FAKE_SYSTEMCTL = """
import json
import os
from pathlib import Path
import subprocess
import sys

home = Path(os.environ["HOME"])
args = sys.argv[1:]
with (home / "systemctl-calls").open("a") as log:
    print(json.dumps(args), file=log)
unit = home / "unit.json"
if args[1] == "show" and unit.exists():
    settings = json.loads(unit.read_text())
    print("LoadState=loaded")
    print(f"ActiveState={settings['active']}")
    print(f"InvocationID={settings['invocation']}")
    print("Environment=" + " ".join(f"{k}={v}" for k, v in settings["env"].items()))
elif args[1] == "show":
    print("LoadState=not-found")
elif args[1] == "start":
    settings = json.loads(unit.read_text())
    child = subprocess.Popen(
        [sys.executable, "-m", "telegram_mcp.entrypoint", "serve"],
        env={**os.environ, **settings["env"], "INVOCATION_ID": settings["invocation"]},
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    settings["active"] = "active"
    unit.write_text(json.dumps(settings))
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

    def serve(self, *args: str, wait: bool = True, **env: str) -> subprocess.Popen:
        process = subprocess.Popen(
            [self.console(), *args], env={**self.env, **env}, cwd=self.home, text=True
        )
        self.processes.append(process)
        deadline = time.monotonic() + 15
        while wait and not self.socket.is_socket():
            assert process.poll() is None and time.monotonic() < deadline
            time.sleep(0.05)
        return process

    def pids(self, name: str) -> list[str]:
        path = self.home / name
        return path.read_text().split() if path.exists() else []

    def systemctl_calls(self) -> list[list[str]]:
        path = self.home / "systemctl-calls"
        lines = path.read_text().splitlines() if path.exists() else []
        return [json.loads(line)[1:] for line in lines]

    def install_unit(self, *, active: str = "inactive", **env: str) -> None:
        env.setdefault("BOKU_HOME", self.env["BOKU_HOME"])
        (self.home / "unit.json").write_text(
            json.dumps({"active": active, "invocation": "fixture-unit", "env": env})
        )

    def add_profile(self, name: str, user_id: int) -> None:
        (self.home / "profiles").mkdir(exist_ok=True)
        (self.home / "profiles" / name).write_text(str(user_id))


@pytest.fixture
def machine(tmp_path_factory):
    # Unix socket paths have a length limit, so keep this directory short.
    home = tmp_path_factory.mktemp("m")
    venv = home / "venv"
    # The console scripts and the daemon run under sys.executable, and -I
    # ignores PYTHONPATH, so a virtual environment carries the fake.
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", venv], check=True)
    (packages,) = venv.glob("lib/python*/site-packages")
    parents = site.getsitepackages()
    (packages / "parent.pth").write_text(
        "".join(f"import site; site.addsitedir({parent!r})\n" for parent in parents)
    )
    (packages / "sitecustomize.py").write_text(FAKE_TELEGRAM)
    python = venv / "bin" / "python"

    def script(path: Path, code: str) -> None:
        path.write_text(f"#!{python}\n{code}")
        path.chmod(0o700)

    for name, module in (("telegram-mcp", "entrypoint"), ("telegram-mcp-bridge", "client")):
        script(venv / "bin" / name, f"from telegram_mcp.{module} import main\nmain()\n")
    (home / "bin").mkdir()
    script(home / "bin" / "systemctl", FAKE_SYSTEMCTL)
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
