"""Exercise the container's main process and the commands that run beside it."""

import asyncio
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

import pytest

from telegram_mcp.session_store import LOGIN_REQUIRED_EXIT, RETRY_LATER_EXIT
from test_daemon import call, connect, one_info, refusal, until

SERVE = Path(__file__).parents[1] / "docker" / "serve.py"
COMMAND = "docker exec -it telegram-mcp telegram-mcp"


@pytest.fixture
def container(machine):
    """A machine with the settings of the image. ``start`` runs its main process."""
    machine.env["TELEGRAM_MCP_COMMAND"] = COMMAND
    machine.env["PATH"] = f"{machine.home / 'venv' / 'bin'}:{machine.env['PATH']}"

    def start(retry_seconds: int = 60) -> subprocess.Popen:
        script = machine.home / "serve.py"
        code = SERVE.read_text()
        assert "RETRY_SECONDS = 60" in code
        script.write_text(code.replace("RETRY_SECONDS = 60", f"RETRY_SECONDS = {retry_seconds}"))
        process = subprocess.Popen(
            [machine.home / "venv" / "bin" / "python", script],
            env=machine.env,
            cwd=machine.home,
            stderr=subprocess.PIPE,
            text=True,
        )
        machine.processes.append(process)
        return process

    machine.start = start
    return machine


def replace_daemon(container, script):
    path = container.home / "venv" / "bin" / "telegram-mcp"
    path.write_text(f"#!{sys.executable}\n{script}")


def wait_for(path):
    deadline = time.monotonic() + 15
    while not path.exists():
        assert time.monotonic() < deadline
        time.sleep(0.02)


def read_until(process, text):
    for line in process.stderr:
        if text in line:
            return
    raise AssertionError(f"The container ended without {text!r}")


@pytest.mark.parametrize("problem", ["missing", "revoked"])
def test_serve_exits_with_its_own_status_without_a_login(machine, problem):
    if problem == "missing":
        (machine.home / "profiles" / "default").unlink()
    else:
        (machine.home / "revoked").touch()
    result = machine.command("serve")
    assert result.returncode == LOGIN_REQUIRED_EXIT
    assert "login for account 'default'" in result.stderr


@pytest.mark.asyncio
async def test_a_revoked_login_is_tried_once_until_a_new_one_is_saved(container):
    (container.home / "revoked").touch()
    process = container.start()
    await asyncio.to_thread(read_until, process, "Waiting for a new login")
    for _ in range(2):
        error = await refusal(container)
        assert error.endswith(f"run this in a terminal: {COMMAND} login")
    assert len(container.pids("connects")) == 1

    (container.home / "revoked").unlink()
    (container.run.parent / "secrets" / "saved").touch()
    await until(container.socket.is_socket, 15)
    report = await one_info(container)
    assert container.pids("connects")[1:] == [str(report["servicePid"])]
    process.send_signal(signal.SIGTERM)
    assert await asyncio.to_thread(process.wait, 10) == 0


@pytest.mark.asyncio
async def test_a_client_waits_for_the_container_to_start_its_daemon(container):
    client = asyncio.create_task(one_info(container))
    await asyncio.sleep(1.5)
    assert not client.done() and not container.pids("connects")
    container.start()
    report = await client
    assert container.pids("connects") == [str(report["servicePid"])]


@pytest.mark.parametrize("ends", ["killed", "login required"])
def test_a_stop_during_startup_ends_the_container(container, ends):
    # The daemon can also find the login unusable just as the signal arrives.
    handler = (
        "signal.SIG_DFL" if ends == "killed" else f"lambda *_: sys.exit({LOGIN_REQUIRED_EXIT})"
    )
    replace_daemon(
        container,
        f"""
import pathlib, signal, sys, time
signal.signal(signal.SIGTERM, {handler})
pathlib.Path("started").touch()
time.sleep(20)
""",
    )
    process = container.start()
    wait_for(container.home / "started")
    process.send_signal(signal.SIGTERM)
    assert process.wait(5) == 0


def test_a_stop_while_the_daemon_process_is_created_is_not_lost(container):
    replace_daemon(container, "import time; time.sleep(20)")
    code = f"""
import os, runpy, signal, subprocess
create = subprocess.Popen
def create_then_stop(*args):
    process = create(*args)
    os.kill(os.getpid(), signal.SIGTERM)
    return process
subprocess.Popen = create_then_stop
runpy.run_path({str(SERVE)!r}, run_name="__main__")
"""
    python = container.home / "venv" / "bin" / "python"
    process = subprocess.Popen([python, "-c", code], env=container.env, cwd=container.home)
    container.processes.append(process)
    assert process.wait(10) == 0


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "setting",
    [
        "TELEGRAM_SESSION_NAME",
        "TELEGRAM_SESSION_STRING",
        "TELEGRAM_SESSION_STRING_WORK",
        "TELEGRAM_SESSION_NAME_not valid",
    ],
)
async def test_login_settings_of_the_old_image_are_ignored(container, setting):
    profile = container.home / "profiles" / "default"
    profile.unlink()
    container.env[setting] = "old-value"
    container.env.update(TELEGRAM_API_ID="1", TELEGRAM_API_HASH="a" * 32)
    process = container.start()
    assert process.stderr.readline().startswith(f"Ignoring {setting}. ")
    await asyncio.to_thread(read_until, process, "Waiting for a new login")
    # A client inherits the setting from the container.
    assert (await refusal(container)).endswith(f"run this in a terminal: {COMMAND} login")
    assert not container.pids("connects")

    container.add_profile("default", 123)
    (container.run.parent / "secrets" / "saved").touch()
    await until(container.socket.is_socket, 15)
    async with connect(container) as client:
        assert '"id": 123' in await call(client, "get_me")
        assert "This connection uses default" in client.greeting.instructions
    process.send_signal(signal.SIGTERM)
    _, log = await asyncio.to_thread(process.communicate, timeout=10)
    assert "Ignoring" not in log and "old-value" not in log


@pytest.mark.asyncio
async def test_a_flood_wait_is_waited_out_without_asking_telegram_again(container):
    (container.home / "flood").write_text("6")
    process = container.start(retry_seconds=1)
    for _ in range(3):
        await asyncio.to_thread(read_until, process, "Trying again")
    assert "Telegram asks for a wait of" in await refusal(container)
    assert len(container.pids("logins")) == 1

    # The wait also holds after the container was killed.
    process.kill()
    process.wait()
    process = container.start(retry_seconds=1)
    await asyncio.to_thread(read_until, process, "Trying again")
    assert len(container.pids("logins")) == 1

    (container.home / "flood").unlink()
    await until(container.socket.is_socket, 15)
    assert len(container.pids("logins")) == 2
    await one_info(container)
    assert process.poll() is None


@pytest.mark.asyncio
async def test_files_of_a_killed_container_do_no_harm(container):
    process = container.start()
    first = (await one_info(container))["servicePid"]
    process.kill()
    process.wait()
    os.kill(first, signal.SIGKILL)
    # Another container's process can have the recorded PID.
    record = container.run / "daemon.json"
    body = json.loads(record.read_text())
    record.write_text(json.dumps({**body, "pid": os.getpid(), "accounts": ["gone"]}))
    (container.run / "flood-wait").write_text("1")
    assert container.socket.exists()

    container.start()
    report = await one_info(container)
    assert report["servicePid"] not in (first, os.getpid())
    assert [account["label"] for account in report["accounts"]] == ["default"]


@pytest.mark.parametrize(
    ("status", "message"),
    [(LOGIN_REQUIRED_EXIT, "Waiting for a new login"), (RETRY_LATER_EXIT, "Trying again")],
)
def test_a_stop_ends_the_wait(container, status, message):
    replace_daemon(container, f"raise SystemExit({status})")
    process = container.start()
    read_until(process, message)
    process.send_signal(signal.SIGTERM)
    assert process.wait(5) == 0


def test_a_start_forgets_the_error_of_the_last_one(container):
    container.command("status")
    error = container.run / "start-error"
    error.write_text("old")
    replace_daemon(
        container, f"import pathlib; raise SystemExit(pathlib.Path({str(error)!r}).exists())"
    )
    assert container.start().wait(10) == 0


def test_other_exits_end_the_container(container):
    replace_daemon(container, "raise SystemExit(3)")
    assert container.start().wait(10) == 3


def test_stop_and_restart_leave_the_daemon_to_docker(container):
    process = container.start()
    wait_for(container.socket)
    refused = container.command("stop")
    assert refused.returncode == 1 and "docker compose stop" in refused.stderr
    assert process.poll() is None

    # Docker ends the restart command together with the container.
    restart = subprocess.Popen(
        [container.console(), "restart"], env=container.env, stdout=subprocess.PIPE, text=True
    )
    container.processes.append(restart)
    assert process.wait(10) == 0
    assert restart.stdout is not None
    assert "Restarting the container" in restart.stdout.readline()
    assert len(container.pids("connects")) == 1
