"""Exercise the console commands and Unix sockets with a fake Telegram account."""

import asyncio
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.types import TextContent
import pytest


@pytest.fixture
def service_env(tmp_path):
    # The stdio launcher and its detached child both load this before importing the package.
    (tmp_path / "sitecustomize.py").write_text(
        """
import os
from pathlib import Path
from types import SimpleNamespace

from telethon import TelegramClient
from telethon.crypto.authkey import AuthKey
from telethon.sessions import StringSession
from telegram_mcp import session_store

async def connect(self):
    with (Path(os.environ["HOME"]) / "connects").open("a") as log:
        print(os.getpid(), file=log)
    if os.environ.get("FIXTURE_FAIL_CONNECT"):
        raise RuntimeError("fake connect failed")

async def authorized(self):
    return True

async def get_me(self):
    return SimpleNamespace(id=123, bot=False)

async def disconnect(self):
    pass

async def get_dialogs(self):
    return []

TelegramClient.connect = connect
TelegramClient.is_user_authorized = authorized
TelegramClient.get_me = get_me
TelegramClient.disconnect = disconnect
TelegramClient.get_dialogs = get_dialogs
session = StringSession()
session.set_dc(2, "192.0.2.1", 443)
session.auth_key = AuthKey(b"f" * 256)
session_store.read_profile = lambda state, name: session_store.Profile(
    123, "a" * 32, session.save(), 123
)
"""
    )
    fake_systemctl = tmp_path / "systemctl"
    fake_systemctl.write_text(
        f"""#!{sys.executable}
import json
import os
from pathlib import Path
import subprocess
import sys

args = sys.argv[1:]
with (Path(os.environ["HOME"]) / "systemctl-calls").open("a") as log:
    print(json.dumps(args), file=log)
if args[1] == "show":
    print("loaded" if os.environ.get("FIXTURE_UNIT") else "not-found")
elif args[1] == "start":
    assert os.environ.get("FIXTURE_UNIT")
    subprocess.Popen(
        [sys.executable, "-m", "telegram_mcp.entrypoint", "serve"],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
"""
    )
    fake_systemctl.chmod(0o700)
    env = {
        "HOME": str(tmp_path),
        "BOKU_HOME": str(tmp_path / "b"),
        "PATH": str(tmp_path),
        "PYTHONPATH": str(tmp_path),
        "JIYUU_MCP_NO_UPDATE_CHECK": "1",
        "TELEGRAM_STORED_ACCOUNTS": "default",
    }
    yield env
    connects = tmp_path / "connects"
    if connects.exists():
        for pid in set(connects.read_text().splitlines()):
            try:
                os.kill(int(pid), signal.SIGTERM)
            except ProcessLookupError:
                pass


def _console(name="telegram-mcp"):
    return str(Path(sys.executable).with_name(name))


async def _mcp_info(env, *args, name="telegram-mcp"):
    params = StdioServerParameters(command=_console(name), args=list(args), env=env)
    async with stdio_client(params) as (reader, writer):
        async with ClientSession(reader, writer) as client:
            await client.initialize()
            result = await client.call_tool("mcp_info")
            assert not result.isError
            content = result.content[0]
            assert isinstance(content, TextContent)
            return json.loads(content.text)


def _socket_path(env):
    return Path(env["BOKU_HOME"]) / "telegram-mcp" / "run" / "mcp.sock"


@pytest.mark.asyncio
@pytest.mark.parametrize("start", ["detached", "concurrent", "stale", "systemd"])
async def test_shared_service(start, service_env, tmp_path):
    path = _socket_path(service_env)
    if start == "stale":
        for directory in reversed(path.parents[:3]):
            directory.mkdir(mode=0o700)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(path))
    if start == "systemd":
        service_env["FIXTURE_UNIT"] = "1"

    requests = 2 if start == "concurrent" else 1
    reports = await asyncio.wait_for(
        asyncio.gather(*(_mcp_info(service_env) for _ in range(requests))), 15
    )
    # A new stdio process can attach once all the previous clients have exited.
    reports.append(await asyncio.wait_for(_mcp_info(service_env), 10))

    pids = (tmp_path / "connects").read_text().splitlines()
    assert len(pids) == 1
    for report in reports:
        assert report["mode"] == "service"
        assert report["socketPath"] == str(path)
        assert report["servicePid"] == report["runtime"]["pid"] == int(pids[0])
        assert report["accounts"][0]["sessionKind"] == "encrypted"
    assert path.stat().st_mode & 0o777 == 0o600
    calls = [json.loads(line) for line in (tmp_path / "systemctl-calls").read_text().splitlines()]
    assert calls == [
        ["--user", "show", "--property=LoadState", "--value", "telegram-mcp.service"],
        *([["--user", "start", "telegram-mcp.service"]] if start == "systemd" else []),
    ]


@pytest.mark.asyncio
async def test_explicit_serve_and_deprecated_alias(service_env, tmp_path):
    process = subprocess.Popen(
        [_console(), "serve"], env=service_env, cwd=tmp_path, stdout=subprocess.DEVNULL
    )
    try:
        path = _socket_path(service_env)

        async def wait_for_socket():
            while not path.is_socket():
                assert process.poll() is None
                await asyncio.sleep(0.05)

        await asyncio.wait_for(wait_for_socket(), 10)
        report = await asyncio.wait_for(_mcp_info(service_env, name="telegram-mcp-bridge"), 10)
        assert report["servicePid"] == process.pid
        assert not (tmp_path / "systemctl-calls").exists()
    finally:
        process.terminate()
        process.wait(timeout=12)


@pytest.mark.asyncio
async def test_standalone(service_env, tmp_path):
    report = await asyncio.wait_for(_mcp_info(service_env, "--standalone"), 10)
    assert report["mode"] == "standalone"
    assert report["socketPath"] is None
    assert report["servicePid"] is None
    assert report["accounts"][0]["sessionKind"] == "encrypted"
    assert not (tmp_path / "systemctl-calls").exists()


def test_failed_start_names_the_step_and_log(service_env):
    result = subprocess.run(
        [_console()],
        env={**service_env, "FIXTURE_FAIL_CONNECT": "1"},
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert result.returncode == 1
    assert "exited before opening its socket" in result.stderr
    assert "/logs/service.log" in result.stderr
    assert not result.stdout


@pytest.mark.parametrize("args", [[], ["--accounts", "work, personal"]])
def test_install_writes_and_enables_without_starting(service_env, tmp_path, args):
    subprocess.run(
        [_console(), "service", "install", *args], env=service_env, check=True, timeout=10
    )
    unit = (tmp_path / ".config/systemd/user/telegram-mcp.service").read_text()
    assert f'ExecStart=:"{_console()}" serve' in unit
    assert f'Environment="BOKU_HOME={service_env["BOKU_HOME"]}"' in unit
    assert "Environment=TELEGRAM_REQUIRE_STORED_ACCOUNTS=1" in unit
    expected = "work,personal" if args else "default"
    assert f"Environment=TELEGRAM_STORED_ACCOUNTS={expected}\n" in unit
    assert "UMask=0077" in unit
    assert "Restart=on-failure" in unit
    assert [
        json.loads(line) for line in (tmp_path / "systemctl-calls").read_text().splitlines()
    ] == [
        ["--user", "daemon-reload"],
        ["--user", "enable", "telegram-mcp.service"],
    ]
    assert not (tmp_path / "connects").exists()
