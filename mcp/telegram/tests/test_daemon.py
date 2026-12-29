"""Exercise the console commands and Unix sockets with a fake Telegram account."""

import asyncio
from contextlib import asynccontextmanager
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import time

from mcp import ClientSession, McpError
from mcp.client.stdio import stdio_client
from mcp.types import InitializeResult, TextContent
import pytest

from telegram_mcp.server_info import current_identity


class Client(ClientSession):
    greeting: InitializeResult


@asynccontextmanager
async def connect(machine, *args, messages=None, **options):
    async def handle(message):
        if messages is not None:
            messages.append(message)

    async with stdio_client(machine.params(*args, **options)) as (reader, writer):
        async with Client(reader, writer, message_handler=handle) as client:
            client.greeting = await client.initialize()
            yield client


async def call(client, tool, **arguments):
    result = await client.call_tool(tool, arguments)
    content = result.content[0]
    assert isinstance(content, TextContent)
    assert not result.isError, content.text
    return content.text


async def info(client):
    return json.loads(await call(client, "mcp_info"))


async def one_info(machine, *args, **options):
    async with connect(machine, *args, **options) as client:
        return await info(client)


async def refusal(machine, **env):
    """The error an MCP client gets from initialize."""
    async with stdio_client(machine.params(**env)) as (reader, writer):
        async with ClientSession(reader, writer) as client:
            with pytest.raises(McpError) as error:
                await asyncio.wait_for(client.initialize(), 15)
            return str(error.value)


async def until(condition, timeout=10):
    deadline = time.monotonic() + timeout
    while not condition():
        assert time.monotonic() < deadline
        await asyncio.sleep(0.02)


def listening(machine):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        return client.connect_ex(str(machine.socket)) == 0


def alive(pid):
    try:
        os.kill(int(pid), 0)
    except ProcessLookupError:
        return False
    # A child of this process stays a zombie until someone waits for it.
    status = Path(f"/proc/{pid}/stat")
    return not status.exists() or status.read_text().rpartition(")")[2].split()[0] != "Z"


@pytest.mark.asyncio
@pytest.mark.parametrize("start", ["detached", "concurrent", "stale", "systemd"])
async def test_clients_share_one_daemon(start, machine):
    if start == "stale":
        for directory in reversed(machine.socket.parents[:3]):
            directory.mkdir(mode=0o700)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(machine.socket))
        machine.socket.chmod(0o600)
    if start == "systemd":
        machine.install_unit()

    count = 5 if start == "concurrent" else 1
    reports = await asyncio.gather(*(one_info(machine) for _ in range(count)))
    # A new client can attach once all the previous ones have exited.
    reports.append(await one_info(machine))

    (pid,) = machine.pids("connects")
    for report in reports:
        assert report["mode"] == "service"
        assert report["socketPath"] == str(machine.socket)
        assert report["servicePid"] == report["runtime"]["pid"] == int(pid)
        assert report["accounts"][0]["sessionKind"] == "encrypted"
    assert machine.socket.stat().st_mode & 0o777 == 0o600
    starts = [args for args in machine.systemctl_calls() if args[0] == "start"]
    assert starts == ([["start", "telegram-mcp.service"]] if start == "systemd" else [])


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("args", "env"),
    [
        (["serve"], {}),
        ([], {"TELEGRAM_MCP_SHARED": "1", "TELEGRAM_EXPOSED_TOOLS": "all"}),
        ([], {"TELEGRAM_BROKER": "1", "TELEGRAM_EXPOSED_TOOLS": "read-only"}),
        (["serve"], {"TELEGRAM_EXPOSED_TOOLS": "nonsense"}),
    ],
)
async def test_every_daemon_launcher_still_works_and_allows_writes(machine, args, env):
    process = machine.serve(*args, **env)
    async with connect(machine, name="telegram-mcp-bridge") as client:
        assert (await info(client))["servicePid"] == process.pid
        assert "send_message" in {tool.name for tool in (await client.list_tools()).tools}
    assert (machine.run / "broker-v1.sock").is_socket() == ("TELEGRAM_BROKER" in env)
    assert (machine.run / "mcp-http.lock").exists()
    assert "start" not in [args[0] for args in machine.systemctl_calls()]


@pytest.mark.asyncio
async def test_daemon_ignores_the_folder_and_environment_of_its_client(machine):
    folder = machine.home / "project"
    folder.mkdir()
    marker = machine.home / "loaded"
    for name in ("json", "sanitize", "telegram_mcp"):
        (folder / f"{name}.py").write_text(f"open({str(marker)!r}, 'w').close()\n")
    params = machine.params(
        TELEGRAM_PROXY_RDNS="false", TELEGRAM_API_HASH="not-for-the-daemon", AGENT_TOKEN="no"
    )
    params.cwd = folder
    async with stdio_client(params) as (reader, writer):
        async with ClientSession(reader, writer) as client:
            await client.initialize()
            report = await info(client)
    assert not marker.exists()
    assert report["envVarsSet"] == ["TELEGRAM_PROXY_RDNS", "TELEGRAM_STORED_ACCOUNTS"]
    if sys.platform == "linux":
        process = Path(f"/proc/{report['servicePid']}")
        assert (process / "cwd").resolve() == machine.run
        assert b"AGENT_TOKEN" not in (process / "environ").read_bytes()


@pytest.mark.asyncio
async def test_a_daemon_killed_between_calls_is_replaced(machine):
    async with connect(machine) as client:
        first = (await info(client))["servicePid"]
        os.kill(first, signal.SIGKILL)
        # A killed process can hold its socket for a moment.
        await until(lambda: not listening(machine))
        second = (await info(client))["servicePid"]
    assert machine.pids("connects") == [str(first), str(second)]


@pytest.mark.asyncio
async def test_a_call_lost_with_its_daemon_is_not_sent_again(machine):
    async with connect(machine) as client:
        first = (await info(client))["servicePid"]
        (machine.home / "slow").write_text("30")
        lost = asyncio.create_task(client.call_tool("get_me"))
        await until(lambda: machine.pids("calls"))
        (machine.home / "slow").unlink()
        os.kill(first, signal.SIGKILL)
        with pytest.raises(McpError, match="outcome is unknown.*not sent again"):
            await asyncio.wait_for(lost, 10)
        assert (await info(client))["servicePid"] != first
    assert machine.pids("calls") == [str(first)]


@pytest.mark.asyncio
async def test_a_killed_client_does_not_disturb_the_others(machine):
    async with connect(machine) as client:
        pid = (await info(client))["servicePid"]
        (machine.home / "slow").write_text("1")
        other = subprocess.Popen(
            [machine.console()],
            env=machine.env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
        )
        assert other.stdin is not None and other.stdout is not None
        initialize = {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "fixture", "version": "1"},
        }
        for message in (
            {"id": 0, "method": "initialize", "params": initialize},
            {"method": "notifications/initialized"},
            {"id": 1, "method": "tools/call", "params": {"name": "get_me", "arguments": {}}},
        ):
            other.stdin.write(json.dumps({"jsonrpc": "2.0", **message}).encode() + b"\n")
        other.stdin.flush()
        await until(lambda: machine.pids("calls"))
        other.kill()
        other.communicate()
        assert (await info(client))["servicePid"] == pid


@pytest.mark.asyncio
async def test_newer_client_upgrades_after_running_calls_finish(machine):
    machine.add_profile("work", 7)
    old = machine.serve("serve", FIXTURE_VERSION="3.2.0a1", TELEGRAM_STORED_ACCOUNTS="work")
    messages = []
    async with connect(machine, messages=messages, FIXTURE_VERSION="3.2.0a1") as early:
        assert (await info(early))["version"] == "3.2.0a1"
        (machine.home / "slow").write_text("2")
        running = asyncio.create_task(call(early, "get_me"))
        await until(lambda: machine.pids("calls"))
        (machine.home / "slow").unlink()
        async with connect(machine) as late:
            report = await info(late)
            assert machine.pids("finished") == [str(old.pid)]
            assert '"id": 7' in await running
            assert report["version"] == current_identity().version
            # The replacement keeps the accounts, and the early client follows.
            assert [account["label"] for account in report["accounts"]] == ["work"]
            assert (await info(early))["servicePid"] == report["servicePid"]
    assert old.wait(5) == 0
    assert "notifications/tools/list_changed" in str(messages)


@pytest.mark.asyncio
async def test_waiting_agents_do_not_hold_up_an_upgrade(machine):
    machine.serve("serve", FIXTURE_VERSION="3.2.0a1")
    async with connect(machine, FIXTURE_VERSION="3.2.0a1") as early:
        waiting = asyncio.create_task(call(early, "wait_for_new_message", timeout=50))
        await asyncio.sleep(0.5)
        report = await asyncio.wait_for(one_info(machine), 15)
        assert report["version"] == current_identity().version
        assert json.loads(await waiting) == {"event": False, "reason": "timeout"}


@pytest.mark.asyncio
async def test_older_client_uses_a_newer_daemon(machine):
    process = machine.serve("serve", FIXTURE_VERSION="99.0.0")
    assert (await one_info(machine))["servicePid"] == process.pid


@pytest.mark.asyncio
@pytest.mark.parametrize("package", ["upgraded", "old"])
async def test_upgrading_a_systemd_daemon_goes_through_systemd(machine, package):
    version = {"FIXTURE_VERSION": "3.2.0a1"}
    old = machine.serve("serve", INVOCATION_ID="fixture-unit", **version)
    machine.install_unit(active="active", **(version if package == "old" else {}))
    async with connect(machine) as client:
        report = await info(client)
        instructions = client.greeting.instructions
    assert old.wait(5) == 0
    assert machine.pids("connects") == [str(old.pid), str(report["servicePid"])]
    assert [c for c in machine.systemctl_calls() if c[0] == "start"] == [
        ["start", "telegram-mcp.service"]
    ]
    if package == "upgraded":
        assert report["version"] == current_identity().version
        assert "older than" not in instructions
    else:
        assert "Upgrade the package that telegram-mcp.service runs" in instructions
        # The next client leaves the restarted daemon alone.
        assert (await one_info(machine))["servicePid"] == report["servicePid"]


@pytest.mark.asyncio
async def test_another_supervisors_daemon_is_not_replaced(machine):
    process = machine.serve("serve", INVOCATION_ID="other", FIXTURE_VERSION="3.2.0a1")
    async with connect(machine) as client:
        assert (await info(client))["servicePid"] == process.pid
        assert "uvx uniquedivine-telegram-mcp@latest restart" in client.greeting.instructions


@pytest.mark.asyncio
async def test_unit_for_another_boku_home_is_ignored(machine):
    machine.install_unit(BOKU_HOME=str(machine.home / "elsewhere"))
    await asyncio.wait_for(one_info(machine), 10)
    assert "start" not in [args[0] for args in machine.systemctl_calls()]


@pytest.mark.asyncio
@pytest.mark.parametrize("busy", ["starting", "stopping"])
async def test_client_waits_for_a_daemon_that_is_starting_or_stopping(machine, busy):
    # This process holds the daemon's lock without a socket, as a daemon does then.
    machine.run.mkdir(parents=True, mode=0o700)
    holder = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import fcntl, sys, time\n"
            "lock = open(sys.argv[1], 'w')\n"
            "fcntl.flock(lock, fcntl.LOCK_EX)\n"
            "print(flush=True)\n"
            "time.sleep(2)\n",
            str(machine.run / "mcp-http.lock"),
        ],
        stdout=subprocess.PIPE,
        umask=0o077,
    )
    assert holder.stdout is not None
    holder.stdout.readline()
    if busy == "starting":
        client = asyncio.create_task(one_info(machine))
        await asyncio.sleep(1.5)
        assert not machine.pids("connects")
        holder.wait()
        process = machine.serve("serve", wait=False)
        # Either this daemon or the client's wins the lock. The client copes with both.
        report = await asyncio.wait_for(client, 15)
        assert report["servicePid"] == int(machine.pids("connects")[0])
        assert process.poll() is None or report["servicePid"] != process.pid
    else:
        await asyncio.wait_for(one_info(machine), 15)
        assert holder.poll() == 0


@pytest.mark.asyncio
async def test_client_that_wants_other_accounts_gets_an_error(machine):
    machine.add_profile("work", 7)
    process = machine.serve("serve")
    error = await refusal(machine, TELEGRAM_STORED_ACCOUNTS="work")
    assert "asks for Telegram accounts work, but the running daemon serves default" in error
    # A leftover plaintext login names an account too.
    error = await refusal(machine, TELEGRAM_SESSION_STRING_WORK="legacy")
    assert "asks for Telegram accounts work" in error
    assert process.poll() is None
    assert (await one_info(machine, TELEGRAM_STORED_ACCOUNTS="default"))["servicePid"]


@pytest.mark.asyncio
@pytest.mark.parametrize("manager", ["detached", "systemd"])
@pytest.mark.parametrize(
    ("problem", "expected"),
    [
        ("missing", "login for account 'work' is missing.* login --profile work$"),
        ("revoked", "login for account 'work' was revoked or has expired.* login --profile work$"),
        ("offline", "could not reach Telegram .*Check the network"),
    ],
)
async def test_agent_sees_why_the_daemon_cannot_start(machine, manager, problem, expected):
    if problem != "missing":
        machine.add_profile("work", 7)
        (machine.home / problem).touch()
    if manager == "systemd":
        machine.install_unit(TELEGRAM_STORED_ACCOUNTS="work")
    error = await refusal(machine, TELEGRAM_STORED_ACCOUNTS="work")
    assert re.search(expected, error)
    if problem != "offline":
        command = f"BOKU_HOME={machine.env['BOKU_HOME']} uvx uniquedivine-telegram-mcp@latest"
        assert command in error
        assert ".log" not in error
    status = machine.command("status")
    assert status.returncode == 1
    assert "not running" in status.stdout


@pytest.mark.asyncio
async def test_a_container_names_its_own_login_command(machine):
    (machine.home / "revoked").touch()
    command = "docker exec -it telegram-mcp telegram-mcp"
    # The detached daemon writes this error, so the setting must reach it.
    error = await refusal(machine, TELEGRAM_MCP_COMMAND=command)
    assert error.endswith(f"run this in a terminal: {command} login")


@pytest.mark.asyncio
async def test_status_restart_and_stop(machine):
    machine.add_profile("work", 7)
    # A leftover setting must not turn a command into a daemon.
    assert machine.command("status", TELEGRAM_MCP_SHARED="1").returncode == 1
    assert "not running" in machine.command("stop").stdout
    async with connect(machine, TELEGRAM_STORED_ACCOUNTS="work") as client:
        first = (await info(client))["servicePid"]
        status = machine.command("status")
        assert status.returncode == 0
        assert f"PID {first}, accounts work" in status.stdout

        started = time.monotonic()
        restarted = machine.command("restart")
        assert restarted.returncode == 0, restarted.stderr
        # The client's open event stream must not delay the shutdown.
        assert time.monotonic() - started < 8
        report = await info(client)
        assert report["servicePid"] != first
        assert f"PID {report['servicePid']}, accounts work" in restarted.stdout
        await until(lambda: not alive(first))

    stopped = machine.command("stop")
    assert "Stopped" in stopped.stdout
    await until(lambda: not alive(report["servicePid"]))
    assert not machine.socket.exists()


@pytest.mark.asyncio
async def test_restart_does_not_drop_a_proxy(machine):
    async with connect(machine, TELEGRAM_PROXY_RDNS="false") as client:
        await info(client)
        restarted = machine.command("restart")
        assert "used TELEGRAM_PROXY_RDNS from an MCP client" in restarted.stdout
        assert len(machine.pids("connects")) == 1
        # The client that has the setting starts the daemon again.
        assert "TELEGRAM_PROXY_RDNS" in (await info(client))["envVarsSet"]


def test_second_daemon_exits(machine):
    machine.serve("serve")
    second = machine.command("serve")
    assert second.returncode == 1
    assert "already running" in second.stderr


def test_removed_standalone_mode_explains_the_commands(machine):
    result = machine.command("--standalone")
    assert result.returncode == 1
    assert "Unknown argument '--standalone'" in result.stderr
    assert "telegram-mcp login" in result.stderr


@pytest.mark.parametrize("args", [[], ["--accounts", "work, personal"]])
def test_install_writes_and_enables_without_starting(machine, args):
    installed = machine.command("service", "install", *args)
    assert installed.returncode == 0, installed.stderr
    unit = (machine.home / ".config/systemd/user/telegram-mcp.service").read_text()
    assert f'ExecStart=:"{machine.console()}" serve' in unit
    assert f'Environment="BOKU_HOME={machine.env["BOKU_HOME"]}"' in unit
    expected = "work,personal" if args else "default"
    assert f"Environment=TELEGRAM_STORED_ACCOUNTS={expected}\n" in unit
    assert "UMask=0077" in unit
    assert "Restart=on-failure" in unit
    assert machine.systemctl_calls() == [["daemon-reload"], ["enable", "telegram-mcp.service"]]
    assert not machine.pids("connects")
