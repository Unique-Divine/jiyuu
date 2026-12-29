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
    environment:
      JIYUU_MCP_NO_UPDATE_CHECK: "1"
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
    return json.loads(result.content[0].text)["servicePid"]


async def two_clients(project: Project) -> tuple[int, int]:
    async with attach(project) as first, attach(project) as second:
        return await asyncio.gather(daemon_pid(first), daemon_pid(second))


def test_container(project):
    project.compose("up", "--build", "--detach")
    deadline = time.monotonic() + 30
    while "docker exec -it telegram-mcp telegram-mcp login" not in project.compose("logs"):
        assert time.monotonic() < deadline
        time.sleep(0.5)

    # The waiting container picks the login up from the volume.
    project.login()
    project.compose("up", "--detach", "--wait", "--wait-timeout", "60")
    first, second = asyncio.run(two_clients(project))
    assert first == second
    assert f"PID {first}, accounts default" in project.exec("telegram-mcp", "status")
    assert project.exec("cat", "/tmp/connects") == "x"

    started = time.monotonic()
    project.compose("stop")
    assert time.monotonic() - started < 10
    state = ["docker", "inspect", "--format", "{{.State.ExitCode}}", project.name]
    assert subprocess.check_output(state, text=True).strip() == "0"

    # The login outlives the container.
    project.compose("down")
    project.compose("up", "--detach", "--wait", "--wait-timeout", "60")
