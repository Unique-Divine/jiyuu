"""Retire one local Herdr chat from outside its terminal. Linux, Python 3.10+."""

from __future__ import annotations

import argparse
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import history

Record = dict[str, Any]
READY = {"idle", "done"}


class Hold(RuntimeError):
    """Leave the pane alone when the next input would be uncertain."""


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise Hold(reason)


def herdr(*args: str) -> Record:
    result = subprocess.run(
        ["herdr", *args], capture_output=True, timeout=4, check=False
    )
    require(result.returncode == 0, f"Herdr {args[0]} {args[1]} failed")
    if args[:2] == ("pane", "close"):
        # This CLI returns an exit status only. Always verify disappearance.
        return {}
    return json.loads(result.stdout)["result"]


def native(agent: Record, pid: int) -> str:
    session = agent.get("agent_session") or {}
    if agent.get("agent") == "agy":
        # AGY 1.6 can omit the Herdr ID. Ignore stale locks on disk.
        ids = history.agy_ids(pid)
        require(len(ids) == 1, "ambiguous AGY conversation")
        uid = ids.pop()
        if session:
            require(
                session.get("kind") == "id"
                and session.get("agent") == "agy"
                and session.get("value") == uid,
                "AGY session mismatch",
            )
        return "agy:" + uid
    require(
        session.get("kind") == "id"
        and session.get("agent") == agent.get("agent")
        and agent.get("agent") in {"codex", "claude"}
        and bool(session.get("value")),
        "missing or unsupported native session",
    )
    return f"{agent['agent']}:{session['value']}"


def process(pid: int) -> tuple[int, int, int] | None:
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    except (FileNotFoundError, ProcessLookupError):
        return None
    # Parent, session, start time. A recycled PID is a different process.
    return int(fields[1]), int(fields[3]), int(fields[19])


def launched_by(provider: int) -> bool:
    """A stale inherited pane ID must never target a different agent."""
    pid = os.getppid()
    while pid > 1:
        if pid == provider:
            return True
        info = process(pid)
        if info is None:
            break
        pid = info[0]
    return False


def socket_id() -> int:
    return Path(os.environ["HERDR_SOCKET_PATH"]).stat().st_ino


def capture(pane: str, chat: str | None, interrupt: bool) -> Record:
    server = socket_id()
    agent = herdr("agent", "get", pane)["agent"]
    info = herdr("pane", "process-info", "--pane", pane)["process_info"]
    shell, provider = info["shell_pid"], info["foreground_process_group_id"]
    identity = native(agent, provider)
    require(
        agent["pane_id"] == pane and (chat is None or chat == identity), "wrong chat"
    )
    require(
        any(
            p["pid"] == provider and p["name"] == agent["agent"]
            for p in info["foreground_processes"]
        ),
        "provider is not foreground",
    )
    sh, app = process(shell), process(provider)
    if sh is None or app is None or sh[1] != shell or app[:2] != (shell, shell):
        raise Hold("cannot establish original processes")
    return {
        "pane": pane,
        "chat": identity,
        "terminal": agent["terminal_id"],
        "tab": agent["tab_id"],
        "workspace": agent["workspace_id"],
        "server": server,
        "shell": shell,
        "shell_start": sh[2],
        "provider": provider,
        "provider_start": app[2],
        "state": agent["agent_status"],
        "seq": agent["state_change_seq"],
        "interrupt": interrupt,
    }


def check(target: Record) -> Record:
    pane = target["pane"]
    require(socket_id() == target["server"], "server changed")
    view = herdr("pane", "get", pane)["pane"]
    require(
        view["terminal_id"] == target["terminal"]
        and view["tab_id"] == target["tab"]
        and view["pane_id"] == pane,
        "terminal changed",
    )
    info = herdr("pane", "process-info", "--pane", pane)["process_info"]
    sh, app = target["shell"], target["provider"]
    sh_info = process(sh)
    require(
        info["shell_pid"] == sh
        and sh_info is not None
        and sh_info[1:] == (sh, target["shell_start"]),
        "shell changed",
    )
    require(
        process(app) == (sh, sh, target["provider_start"])
        and info["foreground_process_group_id"] == app,
        "provider changed",
    )
    agent = herdr("agent", "get", pane)["agent"]
    require(
        native(agent, app) == target["chat"]
        and agent["terminal_id"] == target["terminal"]
        and agent["pane_id"] == pane,
        "chat changed",
    )
    return agent


def interrupt_turn(target: Record) -> None:
    # Only for an explicitly authorized interruption of another chat.
    pane = target["pane"]
    revision = herdr("pane", "get", pane)["pane"]["revision"]
    agent = check(target)
    require(
        agent["state_change_seq"] == target["seq"]
        and agent["agent_status"] == "working"
        and not agent.get("launch_pending"),
        "turn changed",
    )
    guards = []
    if target["chat"].startswith("codex:"):
        guards = [
            "--guard-terminal",
            target["terminal"],
            "--guard-revision",
            str(revision),
            "--guard-chat",
            target["chat"],
        ]
    else:
        require(
            herdr("pane", "get", pane)["pane"]["revision"] == revision, "turn changed"
        )
    require(
        herdr("agent", "send-keys", pane, "ctrl+c", *guards)["type"] == "ok",
        "interrupt unconfirmed",
    )


def record(target: Record, step: str) -> None:
    history.append(Path(target["receipt"]), step, seq=target["seq"])


def retire(target: Record) -> None:
    require(target["state"] in READY | {"working"}, "initial chat state unverified")
    start = time.monotonic()
    while True:
        agent = check(target)
        if agent["agent_status"] in READY:
            if target["state"] in READY:
                require(agent["state_change_seq"] == target["seq"], "new turn")
            target["seq"] = agent["state_change_seq"]
            break
        require(
            agent["agent_status"] == "working"
            and agent["state_change_seq"] == target["seq"],
            "blocked or changed turn",
        )
        elapsed = time.monotonic() - start
        require(elapsed < 90, "turn still running")
        if target["interrupt"] and elapsed > 10:
            interrupt_turn(target)
            record(target, "Ctrl+C sent")
            target["interrupt"] = False
        time.sleep(0.5)

    time.sleep(1)
    # An unrelated job in the shell session would also lose its terminal.
    panes = herdr("pane", "list", "--workspace", target["workspace"])["panes"]
    require(len(panes) > 1, "last workspace pane")
    for path in Path("/proc").glob("[0-9]*/stat"):
        pid = int(path.parent.name)
        info = process(pid)
        if (
            not info
            or pid == target["shell"]
            or (info[1] != target["shell"] and info[0] != target["shell"])
        ):
            continue
        while pid != target["provider"]:
            if not info or info[0] in (1, target["shell"]):
                raise Hold("another shell job")
            pid = info[0]
            info = process(pid)
    agent = check(target)
    require(
        agent["agent_status"] in READY
        and agent["state_change_seq"] == target["seq"]
        and not agent.get("launch_pending"),
        "turn changed",
    )
    herdr("pane", "close", target["pane"])
    record(target, "pane close requested")
    verify_closed(target)


def verify_closed(target: Record) -> None:
    pane = target["pane"]
    for _ in range(20):
        time.sleep(0.3)
        require(socket_id() == target["server"], "server changed")
        panes = herdr("pane", "list", "--workspace", target["workspace"])["panes"]
        if (
            process(target["shell"]) is None
            and process(target["provider"]) is None
            and all(
                p["terminal_id"] != target["terminal"] and p["pane_id"] != pane
                for p in panes
            )
        ):
            record(target, "closed")
            return
    raise Hold("pane removal unconfirmed")


def launch(target: Record) -> None:
    path = history.write(target)
    print(path, flush=True)
    if target["verdict"] == "CONTINUE":
        history.append(path, "progress")
        history.index(path)
        return
    try:
        subprocess.run(
            [
                "systemd-run",
                "--user",
                "--quiet",
                "--collect",
                "--unit=sitrep-" + target["terminal"],
                "--property=RuntimeMaxSec=180",
                *[
                    "--setenv=" + k
                    for k in (
                        "HERDR_ENV",
                        "HERDR_SOCKET_PATH",
                        "PATH",
                        "BOKU_HOME",
                        "BOKU",
                        "CODEX_HOME",
                        "CLAUDE_CONFIG_DIR",
                    )
                    if os.getenv(k)
                ],
                sys.executable,
                str(Path(__file__).resolve()),
                target["verdict"],
                "--worker",
                str(path),
            ],
            check=True,
            timeout=10,
        )
    except (OSError, subprocess.SubprocessError):
        record(target, "held: worker launch failed")
        history.index(path)
        raise


def retry(doc: Record, previous: Record) -> None:
    require(
        os.getenv("HERDR_ENV") == "1"
        and previous.get("pane") != os.environ["HERDR_PANE_ID"],
        "requires a different local pane",
    )
    require(
        doc["state"] == "held" and doc["verdict"] in ("DONE", "DROP"),
        "only held retirements can be retried",
    )
    require(
        bool(previous.get("summary") and previous.get("title")),
        "fresh handoff required",
    )
    require(
        doc["transcript"] and doc["machine"] == socket.gethostname(),
        "resume identity unavailable",
    )
    require(bool(previous.get("pane")), "no original pane")
    previous["seq"] = doc["events"][-1].get("seq", previous["seq"])
    target = capture(previous["pane"], previous["chat"], False)
    for key in (
        "server",
        "workspace",
        "tab",
        "terminal",
        "provider",
        "provider_start",
        "shell",
        "shell_start",
        "seq",
    ):
        require(previous[key] == target[key], "target or turn changed")
    require(target["state"] in READY, "chat busy")
    for key in (
        "verdict",
        "title",
        "summary",
        "evidence",
        "remaining",
        "repo",
        "branch",
        "cwd",
    ):
        target[key] = previous[key]
    launch(target)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("verdict", choices=("DONE", "DROP", "CONTINUE"))
    parser.add_argument("--title", help="short conversation title")
    parser.add_argument(
        "--summary", help="public-safe handoff, without prompts or secrets"
    )
    parser.add_argument("--remaining", default="")
    parser.add_argument("--evidence", action="append", default=[])
    parser.add_argument(
        "--repo", type=Path, help="task repository, defaults to the launch directory"
    )
    parser.add_argument("--pane", help="explicitly authorized other pane")
    parser.add_argument("--chat", help="expected provider:UUID")
    parser.add_argument(
        "--interrupt",
        action="store_true",
        help="authorize one Ctrl+C on a specific other turn",
    )
    parser.add_argument("--worker", help=argparse.SUPPRESS)
    args = parser.parse_args()
    require(os.getenv("HERDR_ENV") == "1", "Herdr required")
    if args.worker:
        path = Path(args.worker)
        require(
            path.parent == history.private_dir() and not path.is_symlink(),
            "invalid receipt path",
        )
        lines = path.read_text().splitlines()
        require(len(lines) == 1, "worker already attempted")
        target = json.loads(lines[0])
        require(
            target["receipt"] == str(path) and target["verdict"] in ("DONE", "DROP"),
            "invalid worker request",
        )
        try:
            retire(target)
        except (
            Hold,
            OSError,
            ValueError,
            KeyError,
            TypeError,
            subprocess.SubprocessError,
        ) as exc:
            record(
                target,
                "held: " + (str(exc) if isinstance(exc, Hold) else type(exc).__name__),
            )
            raise SystemExit(1) from None
        finally:
            history.index(path)
        return
    own = os.environ["HERDR_PANE_ID"]
    if args.pane:
        require(args.pane != own and bool(args.chat), "another pane requires --chat")
    else:
        require(not args.interrupt, "cannot interrupt self")
        if os.getenv("CODEX_THREAD_ID"):
            expected = "codex:" + os.environ["CODEX_THREAD_ID"]
            require(args.chat in (None, expected), "caller mismatch")
            args.chat = expected
    target = capture(args.pane or own, args.chat, args.interrupt)
    if not args.pane:
        require(launched_by(target["provider"]), "provider is not the caller")
    require(bool(args.title and args.summary), "provide --title and --summary")
    require(
        not args.interrupt or args.verdict != "CONTINUE", "cannot interrupt progress"
    )
    transcript, cwd = history.locate(target["chat"])
    if target["chat"].startswith("agy:"):
        cwd = str(Path(f"/proc/{target['provider']}/cwd").resolve(strict=True))
    require(bool(transcript and cwd), "no verified native transcript")
    repo = (args.repo or Path(cwd)).resolve()

    def git(*parts: str) -> str:
        return subprocess.run(
            ["git", "-C", str(repo), *parts],
            capture_output=True,
            check=False,
            text=True,
            timeout=5,
        ).stdout.strip()

    target.update(
        verdict=args.verdict,
        title=args.title,
        summary=args.summary,
        remaining=args.remaining,
        evidence=args.evidence,
        cwd=cwd,
        repo=Path(git("rev-parse", "--show-toplevel") or repo).name,
        branch=git("branch", "--show-current"),
    )
    launch(target)


if __name__ == "__main__":
    try:
        main()
    except Hold as exc:
        sys.exit(f"Held: {exc}")
