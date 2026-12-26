"""Retire one local Herdr chat from outside its terminal. Linux, Python 3.10+."""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

Record = dict[str, Any]
READY = {"idle", "done"}


class Hold(Exception):
    """Leave the pane alone when the next input would be uncertain."""


class GuardMismatch(Hold):
    """Herdr rejected the guarded input before writing any keys."""


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise Hold(reason)


def herdr(*args: str) -> Record:
    result = subprocess.run(
        ["herdr", *args], capture_output=True, timeout=4, check=False
    )
    # Never include screen text, process arguments or drafts in the receipt.
    if result.returncode and args[:2] == ("agent", "send-keys"):
        error = json.loads(result.stderr).get("error", {})
        if error.get("code") == "agent_prompt_guard_mismatch":
            raise GuardMismatch("agent input changed")
    require(result.returncode == 0, f"Herdr {args[0]} {args[1]} failed")
    if args[:2] == ("pane", "send-keys"):
        # This CLI returns an exit status only. Always verify disappearance.
        return {}
    return json.loads(result.stdout)["result"]


def native(agent: Record) -> str:
    session = agent.get("agent_session") or {}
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


def shell_alone(shell: int) -> bool:
    return not any(
        info[0] == shell or info[1] == shell
        for path in Path("/proc").glob("[0-9]*/stat")
        if (pid := int(path.parent.name)) != shell and (info := process(pid))
    )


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
    identity = native(agent)
    require(
        agent["pane_id"] == pane and (chat is None or chat == identity), "wrong chat"
    )
    info = herdr("pane", "process-info", "--pane", pane)["process_info"]
    shell, provider = info["shell_pid"], info["foreground_process_group_id"]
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


def screen(pane: str) -> tuple[list[str], str]:
    read = herdr(
        "pane", "read", pane, "--source", "visible", "--format", "ansi", "--json"
    )["read"]
    return read["text"].splitlines(), str(read["revision"])


def plain(line: str) -> str:
    return re.sub(r"\x1b\[[0-9;:]*m", "", line).strip()


def composer(lines: list[str], codex: bool, pending: bool = False) -> bool:
    visible = [s for s in lines if plain(s)]
    if codex:
        if len(visible) < 3 or "Context " not in plain(visible[-2]):
            return False
        draft = visible[-3]
        if pending:
            return plain(draft) == "› /exit" and "INSERT" in plain(visible[-1])
        return (
            "for shortcuts" in plain(visible[-1])
            and plain(draft) == "› Ask Codex to do anything"
            and "\x1b[2mAsk Codex to do anything\x1b[" in draft
        )
    # Claude draws rules above and below the input. A second line is a draft.
    for i in range(len(visible) - 2, max(len(visible) - 7, 0), -1):
        if plain(visible[i + 1]).startswith("────"):
            return plain(visible[i]) == "❯" and plain(visible[i - 1]).startswith("────")
    return False


def check(target: Record, *, shell: bool = False) -> Record:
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
    if shell:
        require(
            not view.get("agent")
            and not view.get("agent_session")
            and process(app) is None
            and info["foreground_process_group_id"] == sh
            and [p["pid"] for p in info["foreground_processes"]] == [sh]
            and info["foreground_processes"][0]["name"].lstrip("-")
            in {"bash", "zsh", "fish"}
            and shell_alone(sh),
            "shell has another process or agent",
        )
        return view
    require(
        process(app) == (sh, sh, target["provider_start"])
        and info["foreground_process_group_id"] == app,
        "provider changed",
    )
    agent = herdr("agent", "get", pane)["agent"]
    require(
        native(agent) == target["chat"]
        and agent["terminal_id"] == target["terminal"]
        and agent["pane_id"] == pane,
        "chat changed",
    )
    return agent


def send(target: Record, *keys: str, pending: bool = False) -> None:
    # A spinner can change the revision. Only retry a confirmed non-write.
    for attempt in range(5):
        try:
            send_once(target, *keys, pending=pending)
            return
        except GuardMismatch:
            if attempt == 4:
                raise


def send_once(target: Record, *keys: str, pending: bool) -> None:
    pane = target["pane"]
    codex = target["chat"].startswith("codex:")
    lines, revision = screen(pane)
    agent = check(target)
    require(not agent.get("launch_pending"), "launch pending")
    if keys == ("ctrl+c",):
        require(
            target["interrupt"]
            and agent["state_change_seq"] == target["seq"]
            and agent["agent_status"] == "working",
            "turn changed",
        )
    else:
        # Herdr only sets interactive_ready for managed launches. A shell
        # launch has the same foreground process and visible composer.
        require(agent["state_change_seq"] == target["seq"], "new turn")
        require(agent["agent_status"] in READY, "chat busy")
    require(composer(lines, codex, pending), "draft or unknown prompt")
    guards = (
        [
            "--guard-terminal",
            target["terminal"],
            "--guard-chat",
            target["chat"],
            "--guard-revision",
            revision,
        ]
        if codex
        else []
    )
    if not codex:
        require(screen(pane) == (lines, revision), "Claude input changed")
    require(
        herdr("agent", "send-keys", pane, *keys, *guards)["type"] == "ok",
        "agent input unconfirmed",
    )


def record(target: Record, step: str) -> None:
    with Path(target["receipt"]).open("a") as out:
        print(
            json.dumps({"utc": time.strftime("%FT%TZ", time.gmtime()), "step": step}),
            file=out,
        )


def retire(target: Record) -> None:
    pane = target["pane"]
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
            send(target, "ctrl+c")
            record(target, "Ctrl+C sent")
            target["interrupt"] = False
        time.sleep(0.5)

    time.sleep(1)
    send(target, *"/exit", "enter")
    record(target, "/exit sent")
    start = time.monotonic()
    retried = False
    while process(target["provider"]) is not None:
        elapsed = time.monotonic() - start
        require(elapsed < 25, "provider did not exit")
        if (
            not retried
            and elapsed > 2
            and target["chat"].startswith("codex:")
            and composer(screen(pane)[0], True, True)
        ):
            send(target, "enter", pending=True)
            record(target, "submitted pending /exit")
            retried = True
        time.sleep(0.3)

    exit_shell(target)


def exit_shell(target: Record) -> None:
    pane = target["pane"]
    record(target, "provider exited")
    # Only the known empty local shell prompt authorizes a literal command.
    start = time.monotonic()
    while True:
        require(time.monotonic() - start < 10, "no verified empty shell prompt")
        time.sleep(0.4)
        lines, rev = screen(pane)
        if lines and plain(lines[-1]) == "❯":
            check(target, shell=True)
            time.sleep(0.35)
            if screen(pane) == (lines, rev):
                break
    check(target, shell=True)
    require(screen(pane) == (lines, rev), "shell input changed")
    herdr("pane", "send-keys", pane, *"exit", "enter")
    record(target, "exit sent")
    for _ in range(20):
        time.sleep(0.3)
        require(socket_id() == target["server"], "server changed")
        panes = herdr("pane", "list", "--workspace", target["workspace"])["panes"]
        if process(target["shell"]) is None and all(
            p["terminal_id"] != target["terminal"] and p["pane_id"] != pane
            for p in panes
        ):
            record(target, "closed")
            return
    raise Hold("pane removal unconfirmed")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("verdict", choices=("DONE", "DROP"))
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
        target = json.loads(args.worker)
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
    target["verdict"] = args.verdict
    root = Path.home() / ".local/state/sitrep"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        mode="w", dir=root, suffix=".jsonl", delete=False
    ) as out:
        target["receipt"] = out.name
        print(json.dumps(target), file=out)
    print(target["receipt"], flush=True)
    subprocess.run(
        [
            "systemd-run",
            "--user",
            "--quiet",
            "--collect",
            "--unit=sitrep-" + target["terminal"],
            "--property=RuntimeMaxSec=180",
            "--setenv=HERDR_ENV",
            "--setenv=HERDR_SOCKET_PATH",
            "--setenv=PATH",
            sys.executable,
            str(Path(__file__).resolve()),
            args.verdict,
            "--worker",
            json.dumps(target),
        ],
        check=True,
        timeout=10,
    )


if __name__ == "__main__":
    try:
        main()
    except Hold as exc:
        sys.exit(f"Held: {exc}")
