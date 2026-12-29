"""Exercise the container's main process and the commands that run beside it."""

import asyncio
from pathlib import Path
import signal
import subprocess
import sys
import time

import pytest

from telegram_mcp.session_store import LOGIN_REQUIRED_EXIT
from test_daemon import one_info, refusal

SERVE = Path(__file__).parents[1] / "docker" / "serve.py"
COMMAND = "docker exec -it telegram-mcp telegram-mcp"


@pytest.fixture
def container(machine):
    """A machine with the settings of the image. ``start`` runs its main process."""
    machine.env["TELEGRAM_MCP_COMMAND"] = COMMAND
    machine.env["PATH"] = f"{machine.home / 'venv' / 'bin'}:{machine.env['PATH']}"

    def start() -> subprocess.Popen:
        process = subprocess.Popen(
            [machine.home / "venv" / "bin" / "python", SERVE],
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


def test_a_stop_ends_the_wait_for_a_login(container):
    replace_daemon(container, f"raise SystemExit({LOGIN_REQUIRED_EXIT})")
    process = container.start()
    read_until(process, "Waiting for a new login")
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
