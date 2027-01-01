"""Build the image and use it as the README says, with a fake Telegram.

This needs Docker, so pytest doesn't collect it by default. Run `just test-docker`.
"""

import asyncio
from contextlib import asynccontextmanager
import json
import os
from pathlib import Path
import pty
import subprocess
import time

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.types import TextContent
import pytest

PACKAGE = Path(__file__).parents[1]
FAKE = Path(__file__).with_name("docker") / "sitecustomize.py"
LOGIN = "docker exec -it telegram-mcp telegram-mcp login"
WAITING = "Waiting for a new login"
SITE_PACKAGES = "/opt/telegram-mcp/lib/python3.13/site-packages"


class Project:
    """A Compose project of its own, so that it never meets a real container."""

    def __init__(self, directory: Path):
        self.name = f"telegram-mcp-test-{os.getpid()}"
        self.override = directory / "override.yml"
        self.override.write_text(
            f"""
services:
  telegram:
    container_name: {self.name}
    env_file: !reset []
    volumes:
      - {FAKE}:{SITE_PACKAGES}/sitecustomize.py:ro
"""
        )

    def command(self, *args: str) -> list[str]:
        files = ["-f", str(PACKAGE / "docker-compose.yml"), "-f", str(self.override)]
        return ["docker", "compose", "-p", self.name, *files, *args]

    def compose(self, *args: str) -> str:
        return subprocess.run(
            self.command(*args), check=True, stdout=subprocess.PIPE, text=True, timeout=600
        ).stdout

    def exec(self, *args: str) -> str:
        return subprocess.check_output(["docker", "exec", self.name, *args], text=True, timeout=30)

    def inspect(self, field: str) -> str:
        command = ["docker", "inspect", "--format", f"{{{{.{field}}}}}", self.name]
        return subprocess.check_output(command, text=True).strip()

    def wait_for_log(self, text: str, count: int = 1) -> None:
        deadline = time.monotonic() + 30
        while self.compose("logs").count(text) < count:
            assert time.monotonic() < deadline
            time.sleep(0.2)

    def stop(self) -> None:
        started = time.monotonic()
        self.compose("stop")
        assert time.monotonic() - started < 5
        assert self.inspect("State.ExitCode") in ("0", "143")

    def login(self) -> None:
        """Answer the prompts of the login command in a terminal."""
        controller, terminal = pty.openpty()
        with subprocess.Popen(
            self.command("run", "--rm", "telegram", "telegram-mcp", "login", "--qr"),
            stdin=terminal,
            stdout=terminal,
            stderr=terminal,
        ) as process:
            os.close(terminal)
            screen = b""
            for prompt, answer in ((b"apps: ", b"123\n"), (b"API hash: ", b"a" * 32 + b"\n")):
                while prompt not in screen:
                    screen += os.read(controller, 4096)
                os.write(controller, answer)
            while b"saved encrypted" not in screen:
                screen += os.read(controller, 4096)
            assert process.wait(30) == 0
        os.close(controller)


@pytest.fixture
def project(tmp_path):
    project = Project(tmp_path)
    try:
        yield project
    finally:
        print(project.compose("logs"))
        project.compose("down", "--volumes", "--rmi", "local", "--timeout", "5")


@asynccontextmanager
async def attach(project: Project):
    server = StdioServerParameters(
        command="docker", args=["exec", "-i", project.name, "telegram-mcp"]
    )
    async with stdio_client(server) as (reader, writer):
        async with ClientSession(reader, writer) as client:
            await client.initialize()
            yield client


async def daemon_pid(client: ClientSession) -> int:
    result = await client.call_tool("mcp_info", {})
    assert isinstance(result.content[0], TextContent)
    info = json.loads(result.content[0].text)
    # The update notice names a uvx command, which would start a daemon on the host.
    assert "disabled" in info["update"]["notChecked"]
    return info["servicePid"]


async def two_clients(project: Project) -> tuple[int, int]:
    async with attach(project) as first, attach(project) as second:
        return await asyncio.gather(daemon_pid(first), daemon_pid(second))


async def get_me(project: Project) -> str:
    async with attach(project) as client:
        result = await client.call_tool("get_me", {})
        assert isinstance(result.content[0], TextContent)
        return result.content[0].text


def refused_client(project: Project) -> str:
    initialize = {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "smoke", "version": "1"},
    }
    message = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize}
    with subprocess.Popen(
        ["docker", "exec", "-i", project.name, "telegram-mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as client:
        assert client.stdin is not None and client.stdout is not None
        client.stdin.write(json.dumps(message) + "\n")
        client.stdin.flush()
        return json.loads(client.stdout.readline())["error"]["message"]


def test_container(project):
    project.compose("up", "--build", "--detach")
    project.wait_for_log(LOGIN)

    # The waiting container picks the login up from the volume.
    project.login()
    project.compose("up", "--detach", "--wait", "--wait-timeout", "60")
    first, second = asyncio.run(two_clients(project))
    assert first == second
    assert f"PID {first}, accounts default" in project.exec("telegram-mcp", "status")
    assert project.exec("cat", "/tmp/connects") == "x"

    # A revoked login is tried once, and neither Docker nor a client tries it again.
    project.exec("sh", "-c", "rm /tmp/connects; touch /tmp/revoked")
    project.compose("restart")
    project.wait_for_log(WAITING, 2)
    for _ in range(2):
        assert LOGIN in refused_client(project)
    assert project.exec("cat", "/tmp/connects") == "x"
    assert project.inspect("RestartCount") == "0"
    assert project.inspect("State.Running") == "true"
    project.stop()

    # The daemon serves during a flood wait and doesn't ask Telegram again.
    project.compose("start")
    project.exec("sh", "-c", "rm /tmp/revoked; echo 600 >/tmp/flood")
    project.compose("restart")
    project.compose("up", "--detach", "--wait", "--wait-timeout", "60")
    for _ in range(2):
        assert "A wait of 600 seconds" in asyncio.run(get_me(project))
    assert project.exec("cat", "/tmp/floods") == "x"
    assert project.inspect("RestartCount") == "0"
    project.exec("sh", "-c", "rm /tmp/flood; touch /tmp/revoked")
    project.stop()

    # Stop at several points of a start, before and after the login is refused.
    for delay in (0.4, 0.7, 1.0):
        project.compose("start")
        time.sleep(delay)
        project.stop()

    # The login outlives the container.
    project.compose("down")
    project.compose("up", "--detach", "--wait", "--wait-timeout", "60")
    project.stop()
