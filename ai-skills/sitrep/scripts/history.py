"""Local Sitrep receipts and native recovery. See docs/04-sitrep-retirement.md."""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import shlex
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any
from uuid import UUID

Record = dict[str, Any]


def root() -> Path:
    return Path(os.getenv("BOKU_HOME") or Path.home() / ".boku") / "sitrep"


def legacy() -> Path:
    return Path.home() / ".local/state/sitrep"


def utc(stamp: float | None = None) -> str:
    now = (
        dt.datetime.now(dt.UTC)
        if stamp is None
        else dt.datetime.fromtimestamp(stamp, dt.UTC)
    )
    return now.isoformat(timespec="microseconds").replace("+00:00", "Z")


def private_dir() -> Path:
    folder = root() / "receipts"
    for path in (root().parent, root(), folder):
        path.mkdir(mode=0o700, exist_ok=True)
        if (
            path.is_symlink()
            or path.stat().st_uid != os.getuid()
            or path.stat().st_mode & 0o077
        ):
            raise ValueError(f"expected a private directory: {path}")
    return folder


def agy_home() -> Path:
    return Path.home() / ".gemini/antigravity-cli"


def agy_ids(pid: int) -> set[str]:
    # AGY closes idle databases but keeps the conversation's presence lock.
    return {
        path.stem
        for fd in Path(f"/proc/{pid}/fd").glob("*")
        if (path := fd.resolve()).parent == agy_home() / "presence"
        and path.suffix == ".lock"
    }


def locate(chat: str) -> tuple[Path | None, str]:
    provider, _, uid = chat.partition(":")
    if provider not in ("claude", "codex", "agy") or str(UUID(uid)) != uid:
        raise ValueError("invalid session identity")
    if provider == "agy":
        path = agy_home() / "conversations" / f"{uid}.db"
        if not path.is_file() or path.is_symlink():
            return None, ""
        try:
            db = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=1)
            try:
                if db.execute(
                    "SELECT 1 FROM trajectory_meta WHERE cascade_id=? LIMIT 1", (uid,)
                ).fetchone():
                    return path, ""
            finally:
                db.close()
        except sqlite3.Error:
            pass
        return None, ""
    if provider == "codex":
        base = Path(os.getenv("CODEX_HOME") or Path.home() / ".codex")
        files = [
            *base.glob(f"sessions/*/*/*/*-{uid}.jsonl"),
            *base.glob(f"archived_sessions/*-{uid}.jsonl"),
        ]
    else:
        base = Path(os.getenv("CLAUDE_CONFIG_DIR") or Path.home() / ".claude")
        files = list(base.glob(f"projects/*/{uid}.jsonl"))
    paths = {p.resolve() for p in files if p.is_file()}
    if len(paths) != 1:
        return None, ""
    path = paths.pop()
    # Read metadata only. Never copy a prompt or tool response into history.
    with path.open("rb") as stream:
        for _ in range(64):
            line = stream.readline(1024 * 1024)
            if not line or not line.endswith(b"\n"):
                break
            row = json.loads(line)
            if provider == "codex" and row.get("type") == "session_meta":
                meta = row["payload"]
                if meta.get("id") == uid:
                    return path, meta.get("cwd", "")
            if provider == "claude" and row.get("sessionId") == uid and row.get("cwd"):
                return path, row["cwd"]
    return None, ""


def describe(path: Path) -> Record:
    if (
        path.parent not in (legacy(), root() / "receipts")
        or path.is_symlink()
        or not path.is_file()
    ):
        raise ValueError("expected a local Sitrep receipt")
    head, *events = [json.loads(line) for line in path.read_text().splitlines()]
    provider, uid = head["chat"].split(":")
    transcript, cwd = locate(head["chat"])
    cwd = head.get("cwd") or cwd
    started = head.get("started") or utc(path.stat().st_mtime)
    dt.date.fromisoformat(started[:10])
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", started[:10]):
        raise ValueError("invalid receipt date")
    if any(
        not isinstance(event, dict) or not isinstance(event.get("step"), str)
        for event in events
    ):
        raise ValueError("invalid receipt event")
    last = events[-1]["step"] if events else ""
    state = {
        "closed": "closed",
        "force closed": "forced",
        "resume requested": "resuming",
        "resumed": "resumed",
        "resume unverified": "unverified",
        "progress": "open",
    }.get(last, "held" if last.startswith("held:") else "pending")
    args = {
        "codex": ["codex", "--no-daemon", "resume", uid],
        "claude": ["claude", "--resume", uid],
        "agy": ["agy", "--conversation", uid],
    }[provider]
    evidence = head.get("evidence", [])
    if not isinstance(evidence, list) or not all(isinstance(e, str) for e in evidence):
        raise ValueError("invalid evidence")
    return {
        "chat": head["chat"],
        "provider": provider,
        "receipt": str(path),
        "started": started,
        "machine": head.get("machine", socket.gethostname()),
        "verdict": head.get("verdict", "UNKNOWN"),
        "state": state,
        "cwd": cwd,
        "repo": head.get("repo") or Path(cwd).name,
        "branch": head.get("branch", ""),
        "title": head.get("title") or f"{provider} {uid[:12]}",
        "summary": head.get("summary", ""),
        "remaining": head.get("remaining", ""),
        "evidence": evidence,
        "prs": sorted(
            {int(n) for e in evidence for n in re.findall(r"/pull/(\d+)\b", e)}
        ),
        "transcript": str(transcript or ""),
        "resume": shlex.join(args),
        "pane": head.get("pane"),
        "terminal": head.get("terminal"),
        "events": events,
    }


def index(path: Path) -> None:
    # Standalone installs can have an unrelated executable named ud.
    boku = Path(os.getenv("BOKU") or Path.home() / "boku")
    helper = boku / "priv-skills/sitrep/scripts/history.py"
    if helper.resolve() == Path(__file__).resolve() and shutil.which("ud"):
        subprocess.run(
            ["ud", "boku", "sitrep", "import", str(path)],
            check=True,
            timeout=30,
            stdout=subprocess.DEVNULL,
        )


def write(target: Record) -> Path:
    target["started"] = utc()
    target["machine"] = socket.gethostname()
    with tempfile.NamedTemporaryFile(
        mode="w", dir=private_dir(), suffix=".jsonl", delete=False
    ) as f:
        target["receipt"] = f.name
        print(json.dumps(target), file=f)
        f.flush()
        os.fsync(f.fileno())
    path = Path(f.name)
    index(path)
    return path


def append(path: Path, step: str, **details: Any) -> None:
    with path.open("a") as f:
        print(json.dumps({"utc": utc(), "step": step, **details}), file=f)
        f.flush()
        os.fsync(f.fileno())


def transcript_open(pid: int, transcript: str) -> bool:
    if transcript and Path(transcript).parent == agy_home() / "conversations":
        return agy_ids(pid) == {Path(transcript).stem}
    return bool(transcript) and any(
        fd.resolve() == Path(transcript) for fd in Path(f"/proc/{pid}/fd").glob("*")
    )


def verify_resume(path: Path, pane: str, terminal: str, pid: int) -> None:
    from close_chat import herdr

    doc = describe(path)
    chat = doc["chat"]
    for _ in range(90):
        time.sleep(0.5)
        try:
            live = herdr("pane", "get", pane)["pane"]
        except (OSError, RuntimeError, subprocess.SubprocessError):
            break
        if live["terminal_id"] != terminal or not Path(f"/proc/{pid}").exists():
            break
        native = live.get("agent_session") or {}
        if (
            native.get("kind") == "id"
            and f"{native.get('agent')}:{native.get('value')}" == chat
        ) or (not native and transcript_open(pid, doc["transcript"])):
            append(path, "resumed")
            index(path)
            return
    append(path, "held: resume unconfirmed")
    index(path)


def resume(doc: Record) -> None:
    if not doc["transcript"] or not doc["cwd"] or not Path(doc["cwd"]).is_dir():
        raise ValueError(
            "native transcript or directory unavailable; use the saved handoff"
        )
    if doc["machine"] != socket.gethostname():
        raise ValueError("resume on " + doc["machine"])
    viewer = None
    if os.getenv("HERDR_ENV") == "1":
        from close_chat import herdr

        pane = os.environ["HERDR_PANE_ID"]
        viewer = herdr("pane", "get", pane)["pane"]
        for a in herdr("agent", "list")["agents"]:
            session = a.get("agent_session") or {}
            if (
                session.get("agent") == doc["provider"]
                and session.get("value") == doc["chat"].split(":")[1]
            ):
                raise ValueError("already running in " + a["pane_id"])
            if not session and a.get("agent") == doc["provider"]:
                info = herdr("pane", "process-info", "--pane", a["pane_id"])[
                    "process_info"
                ]
                if transcript_open(
                    info["foreground_process_group_id"], doc["transcript"]
                ):
                    raise ValueError("already running in " + a["pane_id"])
    args = shlex.split(doc["resume"])
    if not shutil.which(args[0]):
        raise ValueError("provider unavailable")
    if not sys.stdin.isatty():
        raise ValueError("resume requires an interactive terminal")
    os.chdir(doc["cwd"])
    # New receipt: never append to the original, including an imported legacy file.
    record = {
        k: doc[k]
        for k in (
            "chat",
            "title",
            "cwd",
            "repo",
            "branch",
            "verdict",
            "summary",
            "remaining",
            "evidence",
        )
    }
    path = write(record)
    append(path, "resume requested" if viewer else "resume unverified")
    index(path)
    try:
        if viewer:
            subprocess.Popen(
                [
                    sys.executable,
                    str(Path(__file__).resolve()),
                    "verify",
                    str(path),
                    "--pane",
                    viewer["pane_id"],
                    "--terminal",
                    viewer["terminal_id"],
                    "--pid",
                    str(os.getpid()),
                ],
                start_new_session=True,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        os.execvp(args[0], args)
    except OSError:
        append(path, "held: resume failed")
        index(path)
        raise


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("action", choices=["scan", "resume", "close", "verify"])
    ap.add_argument("path", type=Path, nargs="?")
    ap.add_argument("--pane")
    ap.add_argument("--terminal")
    ap.add_argument("--pid", type=int)
    args = ap.parse_args()
    if args.action == "scan":
        paths = (
            [args.path]
            if args.path
            else [*legacy().glob("*.jsonl"), *(root() / "receipts").glob("*.jsonl")]
        )
        docs = []
        for path in paths:
            try:
                docs.append(describe(path))
            except (
                ValueError,
                KeyError,
                OSError,
                TypeError,
                IndexError,
                AttributeError,
            ):
                if args.path:
                    raise
                print(f"Skipping invalid receipt {path.name}", file=sys.stderr)
        print(json.dumps(sorted(docs, key=lambda d: (d["started"], d["receipt"]))))
        return
    if not args.path:
        ap.error("receipt required")
    doc = describe(args.path)
    if args.action == "verify":
        if (
            args.path.parent != private_dir()
            or not args.pane
            or not args.terminal
            or not args.pid
        ):
            ap.error("missing resume target")
        verify_resume(args.path, args.pane, args.terminal, args.pid)
    elif args.action == "resume":
        resume(doc)
    else:
        from close_chat import retry

        retry(doc, json.loads(args.path.read_text().splitlines()[0]))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, RuntimeError, OSError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
