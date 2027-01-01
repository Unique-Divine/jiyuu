"""Exercise the console commands and Unix sockets with a fake Telegram account."""

import asyncio
from contextlib import asynccontextmanager
import fcntl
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
from mcp.server.fastmcp import FastMCP
from mcp.types import InitializeResult, TextContent
import pytest

from telegram_mcp import daemon
from telegram_mcp.http_service import serve_mcp
from telegram_mcp.server_info import current_identity
from telegram_mcp.session_store import LOGIN_REQUIRED_EXIT, State, StoreError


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


async def call(client, tool, *, fails=False, **arguments):
    result = await client.call_tool(tool, arguments)
    content = result.content[0]
    assert isinstance(content, TextContent)
    assert result.isError == fails, content.text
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
                await asyncio.wait_for(client.initialize(), 30)
            return str(error.value)


async def kill_daemon(machine, client):
    os.kill((await info(client))["servicePid"], signal.SIGKILL)
    await until(lambda: not machine.listening())


async def until(condition, timeout=30):
    deadline = time.monotonic() + timeout
    while not condition():
        assert time.monotonic() < deadline
        await asyncio.sleep(0.02)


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
        names = {tool.name for tool in (await client.list_tools()).tools}
        assert "message_send" in names and "send_message" not in names
        assert '"id": 123' in await call(client, "user_read")
        assert '"id": 123' in await call(client, "get_me")
    assert (machine.run / "broker-v1.sock").is_socket() == ("TELEGRAM_BROKER" in env)
    assert (machine.run / "mcp-http.lock").exists()
    assert "start" not in [args[0] for args in machine.systemctl_calls()]


@pytest.mark.asyncio
async def test_daemon_ignores_the_folder_and_environment_of_its_client(machine):
    marker = machine.home / "loaded"
    # The client imports from its own PYTHONPATH, but only the daemon needs
    # nest_asyncio and uvicorn.
    hostile = {
        "project": ["json", "sanitize", "telegram_mcp"],
        "path": ["nest_asyncio", "uvicorn"],
    }
    for folder, names in hostile.items():
        (machine.home / folder).mkdir()
        for name in names:
            (machine.home / folder / f"{name}.py").write_text(f"open({str(marker)!r}, 'w')\n")
    params = machine.params(
        PYTHONPATH=str(machine.home / "path"),
        TELEGRAM_PROXY_RDNS="false",
        TELEGRAM_API_HASH="not-for-the-daemon",
        AGENT_TOKEN="no",
    )
    params.cwd = machine.home / "project"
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
async def test_daemon_starts_from_a_user_site_install(machine):
    """`pip install --user` puts the package where Python's -I flag hides it."""
    (packages,) = machine.home.glob("venv/lib/python*/site-packages")
    user_site = machine.home / ".local" / packages.relative_to(machine.home / "venv")
    user_site.parent.mkdir(parents=True)
    packages.rename(user_site)
    python = Path(getattr(sys, "_base_executable", sys.executable)).resolve()
    script = Path(machine.console())
    script.write_text(f"#!{python}\n" + script.read_text().partition("\n")[2])
    assert (await one_info(machine))["accounts"][0]["label"] == "default"


@pytest.mark.asyncio
async def test_agent_keeps_its_accounts_when_the_daemon_is_replaced(machine):
    machine.add_profile("work", 7)
    async with connect(machine, TELEGRAM_STORED_ACCOUNTS="work"):
        async with connect(machine) as unset:
            assert '"id": 7' in await call(unset, "get_me")
            await kill_daemon(machine, unset)
            assert '"id": 7' in await call(unset, "get_me")


@pytest.mark.asyncio
async def test_each_connection_sends_from_its_own_account(machine):
    machine.add_profile("work", 7)
    machine.serve("serve", TELEGRAM_STORED_ACCOUNTS="default,work")
    sends = machine.home / "sends"

    async def send(session, message, **arguments):
        return await call(session, "send_message", chat_id=5, message=message, **arguments)

    async with (
        connect(machine, TELEGRAM_STORED_ACCOUNTS="work,default") as work,
        connect(machine, TELEGRAM_STORED_ACCOUNTS="default") as default,
        connect(machine) as unset,
    ):
        await asyncio.gather(
            *(send(work, f"w{i}") for i in range(10)),
            *(send(default, f"d{i}") for i in range(10)),
            *(send(unset, f"u{i}") for i in range(10)),
        )
        expected = {f"{7 if kind == 'w' else 123}:{kind}{i}" for kind in "wdu" for i in range(10)}
        assert set(sends.read_text().split()) == expected
        assert "work (current)" in await call(work, "list_accounts")

        sends.unlink()
        await send(work, "named", account="default")
        assert sends.read_text() == "123:named\n"
        error = await send(work, "unknown", account="home", fails=True)
        assert "Unknown account. Available accounts: default, work" in error
        assert sends.read_text() == "123:named\n"

        await kill_daemon(machine, work)
        await send(work, "after")
        assert sends.read_text().endswith("7:after\n")
        await kill_daemon(machine, work)
        machine.serve("serve", TELEGRAM_STORED_ACCOUNTS="default")
        # Without its own account, the connection goes on with the first one.
        await send(work, "fallback")
        assert sends.read_text().endswith("123:fallback\n")
        assert "Unknown account." in await send(work, "strict", account="work", fails=True)
        assert "strict" not in sends.read_text()


@pytest.mark.asyncio
async def test_instructions_name_the_accounts(machine):
    machine.add_profile("work", 7)
    machine.serve("serve", TELEGRAM_STORED_ACCOUNTS="default,work")
    for env, current in (("work", "work"), ("home", "default")):
        async with connect(machine, TELEGRAM_STORED_ACCOUNTS=env) as client:
            instructions = client.greeting.instructions
            assert "Loaded Telegram accounts: default, work." in instructions
            assert f"This connection uses {current} unless" in instructions


@pytest.mark.asyncio
async def test_daemon_starts_offline_and_recovers_for_every_client(machine):
    offline = machine.home / "offline"
    offline.touch()
    async with connect(machine) as first, connect(machine) as second:
        pid = (await info(first))["servicePid"]
        for _ in range(2):
            await until(lambda: offline.exists())
            for answer in await asyncio.gather(
                call(first, "get_me", fails=True), call(second, "get_me", fails=True)
            ):
                assert json.loads(answer)["error"]["type"] == "offline"
            offline.unlink()
            for answer in await asyncio.gather(call(first, "get_me"), call(second, "get_me")):
                assert '"id": 123' in answer
            assert (await info(second))["accounts"][0]["connection"]["state"] == "ready"
            offline.touch()
            while (await info(second))["accounts"][0]["connection"]["state"] == "ready":
                await asyncio.sleep(0.02)
        assert (await info(first))["servicePid"] == pid


@pytest.mark.asyncio
async def test_a_flood_wait_at_start_is_waited_out(machine):
    (machine.home / "flood").write_text("3600")
    async with connect(machine) as client:
        for _ in range(3):
            message = json.loads(await call(client, "get_me", fails=True))["error"]["message"]
            assert (
                "Telegram is offline (FloodWaitError: Telegram asked for a wait of 3600 seconds"
                in message
            )
        assert len(machine.pids("floods")) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("problem", ["revoked", "missing"])
async def test_a_unit_without_a_login_stays_down_until_the_login_is_back(machine, problem):
    assert machine.command("service", "install").returncode == 0
    unit = (machine.home / ".config/systemd/user/telegram-mcp.service").read_text()
    assert f"RestartPreventExitStatus={LOGIN_REQUIRED_EXIT}\nTimeoutStopSec=45\n" in unit
    machine.install_unit()
    profile = machine.home / "profiles" / "default"
    if problem == "revoked":
        (machine.home / "revoked").touch()
    else:
        profile.unlink()
    assert "Ask the user to run this in a terminal" in await refusal(machine)
    assert machine.command("serve").returncode == LOGIN_REQUIRED_EXIT
    machine.add_profile("default", 123)
    (machine.home / "revoked").unlink(missing_ok=True)
    assert (await one_info(machine))["servicePid"]


@pytest.mark.asyncio
async def test_leftover_plaintext_login_is_reported_as_ignored(machine):
    async with connect(machine, TELEGRAM_SESSION_STRING="1otheraccount") as client:
        assert '"id": 123' in await call(client, "get_me")
        assert "ignores TELEGRAM_SESSION_STRING and uses" in client.greeting.instructions
        assert "1otheraccount" not in client.greeting.instructions
    async with connect(machine) as client:
        assert "ignores" not in client.greeting.instructions


@pytest.mark.asyncio
async def test_a_daemon_killed_between_calls_is_replaced(machine):
    async with connect(machine) as client:
        first = (await info(client))["servicePid"]
        os.kill(first, signal.SIGKILL)
        # A killed process can hold its socket for a moment.
        await until(lambda: not machine.listening())
        second = (await info(client))["servicePid"]
    assert machine.pids("connects") == [str(first), str(second)]


@pytest.mark.asyncio
async def test_a_call_lost_with_its_daemon_is_not_sent_again(machine):
    async with connect(machine) as client:
        first = (await info(client))["servicePid"]
        (machine.home / "hold").touch()
        lost = asyncio.create_task(client.call_tool("get_me"))
        await until(lambda: machine.pids("calls"))
        os.kill(first, signal.SIGKILL)
        await until(lambda: not machine.listening())
        (machine.home / "hold").unlink()
        with pytest.raises(McpError, match="outcome is unknown.*not sent again"):
            await asyncio.wait_for(lost, 30)
        assert (await info(client))["servicePid"] != first
    assert machine.pids("calls") == [str(first)]


@pytest.mark.asyncio
async def test_a_killed_client_does_not_disturb_the_others(machine):
    async with connect(machine) as client:
        pid = (await info(client))["servicePid"]
        (machine.home / "hold").touch()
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
        (machine.home / "hold").unlink()
        assert (await info(client))["servicePid"] == pid


@pytest.mark.asyncio
async def test_newer_client_upgrades_an_idle_daemon_only(machine):
    machine.add_profile("work", 7)
    old = machine.serve("serve", FIXTURE_VERSION="3.1.0a1", TELEGRAM_STORED_ACCOUNTS="work")
    messages = []
    async with connect(machine, messages=messages, FIXTURE_VERSION="3.1.0a1") as early:
        assert (await info(early))["version"] == "3.1.0a1"
        (machine.home / "hold").touch()
        running = asyncio.create_task(call(early, "get_me"))
        await until(lambda: machine.pids("calls"))
        # New clients attach during the call, and other agents' calls go on.
        for _ in range(2):
            async with connect(machine) as client:
                assert (await info(client))["servicePid"] == old.pid
                assert "It is busy with a call" in client.greeting.instructions
                waiting = await call(early, "wait_for_new_message", timeout=0.5)
                assert json.loads(waiting)["reason"] == "timeout"
        assert not running.done()
        (machine.home / "hold").unlink()
        assert '"id": 7' in await running

        async with connect(machine) as late:
            report = await info(late)
            assert report["version"] == current_identity().version
            # The replacement keeps the accounts, and the early client follows.
            assert [account["label"] for account in report["accounts"]] == ["work"]
            assert (await info(early))["servicePid"] == report["servicePid"]
    assert old.wait(5) == 0
    assert "notifications/tools/list_changed" in str(messages)


@pytest.mark.asyncio
async def test_waiting_agents_do_not_hold_up_an_upgrade(machine):
    machine.serve("serve", FIXTURE_VERSION="3.1.0a1")
    async with connect(machine, FIXTURE_VERSION="3.1.0a1") as early:
        waiting = asyncio.create_task(call(early, "wait_for_new_message", timeout=50))
        await asyncio.sleep(0.5)
        report = await asyncio.wait_for(one_info(machine), 30)
        assert report["version"] == current_identity().version
        assert json.loads(await waiting) == {"event": False, "reason": "timeout"}


@pytest.mark.asyncio
async def test_older_client_uses_a_newer_daemon(machine):
    process = machine.serve("serve", FIXTURE_VERSION="99.0.0")
    assert (await one_info(machine))["servicePid"] == process.pid


@pytest.mark.asyncio
@pytest.mark.parametrize("package", ["upgraded", "old"])
async def test_upgrading_a_systemd_daemon_goes_through_systemd(machine, package):
    version = {"FIXTURE_VERSION": "3.1.0a1"}
    # The process outlives its lock, so systemd still calls the unit active and
    # ignores a start.
    (machine.home / "linger").touch()
    old = machine.serve("serve", INVOCATION_ID="fixture-unit-0", **version)
    machine.install_unit(runs=old, **(version if package == "old" else {}))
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
        assert "upgrade the package that telegram-mcp.service runs" in instructions
        # The next client leaves the restarted daemon alone.
        assert (await one_info(machine))["servicePid"] == report["servicePid"]


@pytest.mark.asyncio
@pytest.mark.parametrize("supervisor", [{"INVOCATION_ID": "other"}, {"TELEGRAM_BROKER": "1"}])
async def test_another_supervisors_daemon_is_not_replaced(machine, supervisor):
    process = machine.serve("serve", FIXTURE_VERSION="3.1.0a1", **supervisor)
    async with connect(machine) as client:
        assert (await info(client))["servicePid"] == process.pid
        assert "Another service manager runs it" in client.greeting.instructions
        assert "@latest restart" not in client.greeting.instructions
    for command in ("stop", "restart"):
        result = machine.command(command)
        assert result.returncode == 1
        assert "Stop or restart it there" in result.stderr
    assert "Started by another service manager" in machine.command("status").stdout
    assert process.poll() is None
    assert machine.pids("connects") == [str(process.pid)]


@pytest.mark.asyncio
@pytest.mark.parametrize("then", ["returns", "handed over"])
async def test_clients_wait_for_a_service_that_restarts_its_daemon(machine, then):
    service = {"INVOCATION_ID": "other", "TELEGRAM_BROKER": "1"}
    process = machine.serve(**service)
    async with connect(machine) as client:
        await info(client)
        process.terminate()
        await asyncio.to_thread(process.wait)
        waiting = asyncio.create_task(info(client))
        await asyncio.sleep(2)
        assert machine.pids("connects") == [str(process.pid)]
        if then == "returns":
            process = machine.serve(**service)
            assert (await waiting)["servicePid"] == process.pid
            assert (machine.run / "broker-v1.sock").is_socket()
        else:
            stopped = await asyncio.to_thread(machine.command, "stop")
            assert stopped.returncode == 0, stopped.stderr
            assert (await waiting)["servicePid"] != process.pid
            assert "Started by an MCP client" in machine.command("status").stdout


@pytest.mark.asyncio
async def test_a_service_that_does_not_return_is_explained(tmp_path, monkeypatch):
    monkeypatch.setenv("BOKU_HOME", str(tmp_path / "b"))
    monkeypatch.setattr(daemon, "find_unit", lambda state: None)
    monkeypatch.setattr(daemon, "_start_detached", lambda *args: pytest.fail("started a daemon"))
    state = State.discover()
    record = {"version": "3.1.0", "pid": 1, "accounts": ["default"], "connectionSettings": []}
    state.last_daemon.write_text(json.dumps({**record, "invocationId": "other"}))
    with pytest.raises(StoreError, match="start it there.* run this once in a terminal: .* stop"):
        await daemon.connect_or_start(state, time.monotonic() + 1)


@pytest.mark.asyncio
async def test_client_without_the_daemons_proxy_does_not_replace_it(machine):
    proxy = {"TELEGRAM_PROXY_RDNS": "false"}
    process = machine.serve("serve", FIXTURE_VERSION="3.1.0a1", **proxy)
    async with connect(machine) as client:
        assert (await info(client))["servicePid"] == process.pid
        assert "uses TELEGRAM_PROXY_RDNS, which this client" in client.greeting.instructions
        await kill_daemon(machine, client)
        with pytest.raises(McpError, match="used TELEGRAM_PROXY_RDNS, which this client"):
            await info(client)
        assert len(machine.pids("connects")) == 1
        async with connect(machine, **proxy) as other:
            assert "TELEGRAM_PROXY_RDNS" in (await info(other))["envVarsSet"]
            assert (await info(client))["version"] == current_identity().version


@pytest.mark.asyncio
@pytest.mark.parametrize("manager", ["detached", "systemd"])
@pytest.mark.parametrize("command", ["stop", "restart"])
async def test_a_hung_daemon_is_killed(machine, manager, command):
    if manager == "systemd":
        machine.install_unit()
    pid = (await one_info(machine))["servicePid"]
    machine.freeze(pid)
    result = await asyncio.to_thread(machine.command, command)
    assert result.returncode == 0, result.stderr
    assert f"PID {pid}) does not answer. Killing it" in result.stdout
    await until(lambda: not alive(pid))
    assert machine.listening() == (command == "restart")


@pytest.mark.asyncio
@pytest.mark.parametrize("proxy", [{}, {"TELEGRAM_PROXY_RDNS": "false"}])
async def test_restarting_a_hung_daemon_keeps_its_accounts_and_proxy(machine, proxy):
    machine.add_profile("work", 7)
    async with connect(machine, TELEGRAM_STORED_ACCOUNTS="work", **proxy) as client:
        machine.freeze((await info(client))["servicePid"])
    result = await asyncio.to_thread(machine.command, "restart")
    assert result.returncode == 0, result.stderr
    if proxy:
        assert "It used TELEGRAM_PROXY_RDNS from an MCP client" in result.stdout
        assert not machine.listening()
    async with connect(machine, **proxy) as client:
        assert '"id": 7' in await call(client, "get_me")
        assert ("TELEGRAM_PROXY_RDNS" in (await info(client))["envVarsSet"]) == bool(proxy)


@pytest.mark.asyncio
async def test_new_client_after_a_crash_keeps_accounts_and_proxy_until_stop(machine):
    machine.add_profile("work", 7)
    proxy = {"TELEGRAM_PROXY_RDNS": "not-for-disk"}
    async with connect(machine, TELEGRAM_STORED_ACCOUNTS="work", **proxy) as client:
        await kill_daemon(machine, client)
    error = await refusal(machine)
    assert "used TELEGRAM_PROXY_RDNS, which this client does not have" in error
    record = machine.run / "daemon.json"
    assert record.stat().st_mode & 0o777 == 0o600
    assert "not-for-disk" not in record.read_text()
    async with connect(machine, **proxy) as client:
        assert '"id": 7' in await call(client, "get_me")
        await kill_daemon(machine, client)
    # The error names this command for a user who dropped the proxy.
    assert re.search(r"to run: .* stop, and then to reconnect", error)
    assert machine.command("stop").returncode == 0
    async with connect(machine) as client:
        assert '"id": 123' in await call(client, "get_me")


@pytest.mark.asyncio
async def test_restart_changes_accounts_while_an_agent_waits_for_messages(machine):
    machine.add_profile("work", 7)

    async def poll(client):
        while True:
            try:
                await call(client, "wait_for_new_message", timeout=20)
            except McpError:
                await asyncio.sleep(0.05)

    async with connect(machine) as waiting:
        await info(waiting)
        polling = [asyncio.create_task(poll(waiting)) for _ in range(3)]
        await asyncio.sleep(0.5)
        result = await asyncio.to_thread(
            machine.command, "restart", TELEGRAM_STORED_ACCOUNTS="work"
        )
        for task in polling:
            task.cancel()
    assert result.returncode == 0, result.stderr
    assert "accounts work" in machine.command("status").stdout


@pytest.mark.asyncio
@pytest.mark.parametrize("command", ["stop", "restart"])
async def test_a_hung_daemon_with_a_full_queue_is_killed(machine, command):
    pid = (await one_info(machine))["servicePid"]
    machine.freeze(pid)
    with pytest.raises(BlockingIOError):
        while True:
            with socket.socket(socket.AF_UNIX) as queued:
                queued.setblocking(False)
                queued.connect(str(machine.socket))
    assert "not responding" in (await asyncio.to_thread(machine.command, "status")).stderr
    result = await asyncio.to_thread(machine.command, command)
    assert result.returncode == 0, result.stderr
    assert f"PID {pid}) does not answer. Killing it" in result.stdout
    await until(lambda: not alive(pid))
    assert machine.listening() == (command == "restart")


@pytest.mark.asyncio
async def test_only_the_pid_from_the_socket_is_signalled(tmp_path, monkeypatch):
    """A daemon in another PID namespace reports a PID that is wrong here."""
    monkeypatch.setenv("BOKU_HOME", str(tmp_path / "b"))
    state = State.discover()
    bystander = await asyncio.create_subprocess_exec("sleep", "60")
    try:
        monkeypatch.setattr("telegram_mcp.http_service.os.getpid", lambda: bystander.pid)
        stop = asyncio.Event()
        serving = asyncio.create_task(
            serve_mcp(state, FastMCP("fixture"), accounts=("a",), stop=stop)
        )
        await until(state.mcp_socket.is_socket)
        monkeypatch.undo()
        running = await daemon.status(state)
        assert running is not None and running.pid == os.getpid()
        assert json.loads(state.last_daemon.read_text())["pid"] == bystander.pid
        # A stale or foreign PID does not hold the daemon's lock.
        assert not daemon._holds_daemon_lock(state, bystander.pid)
        stop.set()
        await serving
    finally:
        bystander.kill()
        await bystander.wait()

    signals = []
    monkeypatch.setattr(daemon.os, "kill", lambda *args: signals.append(args))
    with pytest.raises(StoreError, match="runs in a container"):
        await daemon._terminate(state, daemon.Status(0))
    assert not signals


@pytest.mark.asyncio
async def test_a_daemon_in_a_terminal_under_systemd_can_be_stopped(machine):
    controller, terminal = os.openpty()
    try:
        process = machine.serve("serve", stdin=terminal, INVOCATION_ID="terminal-service")
        result = machine.command("stop")
        assert result.returncode == 0, result.stderr
        assert process.wait(5) == 0
    finally:
        os.close(terminal)
        os.close(controller)


@pytest.mark.asyncio
async def test_stop_lets_a_long_call_finish(machine):
    async with connect(machine) as client:
        await info(client)
        (machine.home / "hold").touch()
        running = asyncio.create_task(call(client, "get_me"))
        await until(lambda: machine.pids("calls"))
        stopping = asyncio.create_task(asyncio.to_thread(machine.command, "stop"))
        state = State(machine.run.parent)
        while (current := await daemon.status(state)) and not current.draining:
            await asyncio.sleep(0.02)
        await asyncio.sleep(1)
        assert not running.done() and not stopping.done()
        (machine.home / "hold").unlink()
        stopped = await stopping
        assert "Killing" not in stopped.stdout
        assert '"id": 123' in await running


@pytest.mark.asyncio
async def test_status_and_stop_see_a_daemon_that_is_starting(machine):
    (machine.home / "hold-start").touch()
    client = asyncio.create_task(one_info(machine))
    await until(lambda: machine.pids("connects"))
    status = await asyncio.to_thread(machine.command, "status")
    assert (status.returncode, status.stdout) == (1, "The Telegram MCP daemon is starting.\n")
    stopping = subprocess.Popen(
        [machine.console(), "stop"], env=machine.env, stdout=subprocess.PIPE, text=True
    )
    assert stopping.stdout is not None
    assert "Waiting for" in await asyncio.to_thread(stopping.stdout.readline)
    (machine.home / "hold-start").unlink()
    assert "Stopped" in (await asyncio.to_thread(stopping.communicate))[0]
    await until(lambda: not alive(machine.pids("connects")[0]))
    await asyncio.gather(client, return_exceptions=True)


@pytest.mark.asyncio
async def test_login_held_by_an_older_server_is_explained(machine):
    """A per-agent server from before 3.1.0 holds only the lock on the login."""
    machine.serve("serve")
    (lock,) = machine.run.glob("authorization-*.lock")
    machine.processes[0].kill()
    machine.processes[0].wait()
    with lock.open() as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        assert "still runs an older Telegram MCP. Close those agents" in await refusal(machine)
        assert "Close those agents" in machine.command("status").stdout
        assert "Close those agents" in machine.command("restart").stderr
    assert await one_info(machine)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("problem", "expected"),
    [
        ("relative", "BOKU_HOME must be an absolute path"),
        ("read-only", "cannot use its state directory .*Permission denied.* Set BOKU_HOME"),
        ("not private", "must be private and owned by this user: .*/run"),
        ("too long", "BOKU_HOME is too long. .* Set BOKU_HOME to a shorter path"),
    ],
)
async def test_setup_problem_reaches_the_agent(machine, problem, expected):
    home = Path(machine.env["BOKU_HOME"])
    if problem == "relative":
        home = Path("relative")
    elif problem == "read-only":
        home.mkdir(mode=0o500)
        home = home / "b"
    elif problem == "not private":
        machine.run.mkdir(parents=True)
        machine.run.chmod(0o755)
    else:
        home = home / ("x" * 100)
        home.parent.mkdir()
    assert re.search(expected, await refusal(machine, BOKU_HOME=str(home)))
    status = machine.command("status", BOKU_HOME=str(home))
    assert status.returncode == 1
    assert re.search(expected, status.stderr)
    assert "Traceback" not in status.stderr


@pytest.mark.asyncio
async def test_unknown_account_lists_the_valid_ones(machine):
    async with connect(machine) as client:
        error = json.loads(await call(client, "get_me", account="work", fails=True))["error"]
        assert error["type"] == "unknown_account"
        assert error["message"] == "Unknown account. Available accounts: default"


@pytest.mark.asyncio
async def test_unit_for_another_boku_home_is_ignored(machine):
    machine.install_unit(BOKU_HOME=str(machine.home / "elsewhere"))
    await asyncio.wait_for(one_info(machine), 30)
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
        report = await asyncio.wait_for(client, 30)
        assert report["servicePid"] == int(machine.pids("connects")[0])
        assert process.poll() is None or report["servicePid"] != process.pid
    else:
        await asyncio.wait_for(one_info(machine), 30)
        assert holder.poll() == 0


@pytest.mark.asyncio
@pytest.mark.parametrize("manager", ["detached", "systemd"])
@pytest.mark.parametrize(
    ("problem", "expected"),
    [
        ("missing", "login for account 'work' is missing.* login --profile work$"),
        ("revoked", "login for account 'work' was revoked or has expired.* login --profile work$"),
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
    assert f"BOKU_HOME={machine.env['BOKU_HOME']} uvx uniquedivine-telegram-mcp@latest" in error
    assert ".log" not in error
    status = machine.command("status")
    assert status.returncode == 1
    assert "not running" in status.stdout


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
    assert "Agents that are still connected start it again" in stopped.stdout
    assert "Traceback" not in (machine.run.parent / "logs" / "service.log").read_text()
    await until(lambda: not alive(report["servicePid"]))
    assert not machine.socket.exists()


@pytest.mark.asyncio
async def test_restart_does_not_drop_a_proxy(machine):
    async with connect(machine, TELEGRAM_PROXY_RDNS="false") as client:
        await info(client)
        restarted = machine.command("restart")
        assert "It used TELEGRAM_PROXY_RDNS from an MCP client" in restarted.stdout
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
    assert "Unknown or incomplete command: '--standalone'" in result.stderr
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
