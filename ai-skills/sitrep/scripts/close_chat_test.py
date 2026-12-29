"""Simulated Herdr and process transitions. No live terminal input."""

from __future__ import annotations

import sys
from typing import TYPE_CHECKING

import pytest

# isort: split
import close_chat as close

if TYPE_CHECKING:
    from pathlib import Path


class Session:
    def __init__(self, provider: str):
        self.provider = provider
        self.state = "done"
        self.seq = 3
        self.time = 0.0
        self.keys: list[str] = []
        self.terminal = "original"
        self.chat = "abc"
        self.launch_pending = False
        self.sibling = {"pane_id": "other", "terminal_id": "keep"}

    def process(self, pid: int) -> tuple[int, int, int] | None:
        if pid == 10 and self.state != "gone":
            return 1, 10, 111
        if pid == 20 and self.state not in ("shell", "gone"):
            return 10, 10, 222
        return None

    def cli(self, *args: str) -> close.Record:
        kind, action, *rest = args
        pane = {
            "pane_id": "p",
            "tab_id": "tab",
            "revision": 5,
            "workspace_id": "w",
            "terminal_id": self.terminal,
        }
        live = self.process(20) is not None
        if action == "list":
            return {"panes": [self.sibling] + ([pane] if self.process(10) else [])}
        assert "p" in rest
        if action == "get":
            if live:
                # Shell-launched agents omit interactive_ready, even when done.
                if self.launch_pending:
                    pane["launch_pending"] = True
                pane.update(
                    agent=self.provider,
                    agent_status=self.state,
                    state_change_seq=self.seq,
                    agent_session={
                        "kind": "id",
                        "agent": self.provider,
                        "value": self.chat,
                    },
                )
            return {kind: pane}
        if action == "process-info":
            return {
                "process_info": {
                    "shell_pid": 10,
                    "foreground_process_group_id": 20 if live else 10,
                    "foreground_processes": [{"pid": 20, "name": self.provider}]
                    if live
                    else [{"pid": 10, "name": "bash"}],
                }
            }
        if action == "close":
            assert args == ("pane", "close", "p") and self.state == "done"
            self.state = "gone"
            return {}
        assert args[:4] == ("agent", "send-keys", "p", "ctrl+c")
        assert self.state == "working"
        assert "--guard-terminal" in args and "--guard-revision" in args
        assert "--guard-chat" in args
        self.keys.append("ctrl+c")
        self.state = "done"
        self.seq += 1
        return {"type": "ok"}


def fixture(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    provider: str = "codex",
    state: str = "done",
    interrupt: bool = False,
) -> tuple[Session, close.Record]:
    sim = Session(provider)
    sim.state = state
    monkeypatch.setattr(close, "herdr", sim.cli)
    monkeypatch.setattr(close, "process", sim.process)
    monkeypatch.setattr(close, "socket_id", lambda: 42)
    monkeypatch.setattr(close.Path, "glob", lambda *args: [])
    monkeypatch.setattr(close.time, "monotonic", lambda: sim.time)
    monkeypatch.setattr(
        close.time, "sleep", lambda seconds: setattr(sim, "time", sim.time + seconds)
    )
    data = close.capture("p", provider + ":abc", interrupt)
    data["receipt"] = str(tmp_path / "receipt")
    return sim, data


@pytest.mark.parametrize("provider", ["claude", "codex"])
def test_exit(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, provider: str) -> None:
    sim, data = fixture(monkeypatch, tmp_path, provider)
    close.retire(data)
    assert sim.state == "gone" and not sim.keys
    assert '"closed"' in (tmp_path / "receipt").read_text()


@pytest.mark.parametrize(
    ("attr", "value"),
    [
        ("terminal", "new"),
        ("chat", "new"),
        ("seq", 4),
        ("state", "blocked"),
        ("launch_pending", True),
    ],
)
def test_hold(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, attr: str, value: str | int
) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    setattr(sim, attr, value)
    with pytest.raises(close.Hold):
        close.retire(data)
    assert not sim.keys


@pytest.mark.parametrize("interrupt", [False, True])
def test_interrupt(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, interrupt: bool
) -> None:
    sim, data = fixture(monkeypatch, tmp_path, state="working", interrupt=interrupt)
    if interrupt:
        close.retire(data)
        assert sim.keys == ["ctrl+c"]
    else:
        with pytest.raises(close.Hold, match="still running"):
            close.retire(data)
        assert not sim.keys


def test_last_workspace_pane(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, data = fixture(monkeypatch, tmp_path)

    def cli(*args: str) -> close.Record:
        if args[:2] == ("pane", "list"):
            return {"panes": [{"pane_id": "p"}]}
        return sim.cli(*args)

    monkeypatch.setattr(close, "herdr", cli)
    with pytest.raises(close.Hold, match="last workspace pane"):
        close.retire(data)
    assert sim.state == "done"


def test_unconfirmed_removal(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, data = fixture(monkeypatch, tmp_path)

    def cli(*args: str) -> close.Record:
        if args[:2] == ("pane", "close"):
            return {}
        return sim.cli(*args)

    monkeypatch.setattr(close, "herdr", cli)
    with pytest.raises(close.Hold, match="unconfirmed"):
        close.retire(data)
    assert '"closed"' not in (tmp_path / "receipt").read_text()


@pytest.mark.parametrize("verdict", ["report-only"])
def test_no_launch(monkeypatch: pytest.MonkeyPatch, verdict: str) -> None:
    monkeypatch.setattr(sys, "argv", ["close_chat.py", verdict])
    with pytest.raises(SystemExit) as err:
        close.main()
    assert err.value.code == 2


def test_explicit_target(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, _ = fixture(monkeypatch, tmp_path)
    with pytest.raises(close.Hold, match="wrong chat"):
        close.capture("p", "codex:replacement", False)
    assert not sim.keys


def test_no_self_interrupt(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("HERDR_ENV", "1")
    monkeypatch.setenv("HERDR_PANE_ID", "p")
    monkeypatch.setattr(sys, "argv", ["close_chat.py", "DONE", "--interrupt"])
    with pytest.raises(close.Hold, match="cannot interrupt self"):
        close.main()


def test_stale_caller(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    fixture(monkeypatch, tmp_path)
    monkeypatch.setattr(close.os, "getppid", lambda: 20)
    assert close.launched_by(20)
    assert not close.launched_by(21)


def test_progress(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.setenv("BOKU_HOME", str(tmp_path / "state"))
    monkeypatch.setattr(close.history, "index", lambda path: None)
    monkeypatch.setattr(
        close.subprocess, "run", lambda *a, **kw: pytest.fail("worker launched")
    )
    data = {"verdict": "CONTINUE", "chat": "codex:00000000-0000-0000-0000-000000000001"}
    close.launch(data)
    path = close.history.private_dir().joinpath(data["receipt"])
    assert close.history.describe(path)["state"] == "open"
    assert path.stat().st_mode & 0o077 == 0


def test_other_job(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    monkeypatch.setattr(close.Path, "glob", lambda *a: [tmp_path / "30/stat"])
    monkeypatch.setattr(
        close, "process", lambda pid: (10, 10, 123) if pid == 30 else sim.process(pid)
    )
    with pytest.raises(close.Hold, match="another shell job"):
        close.retire(data)
    assert not sim.keys


def test_retry_bound_to_held_turn(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    monkeypatch.setenv("HERDR_ENV", "1")
    monkeypatch.setenv("HERDR_PANE_ID", "other")
    doc = {
        "state": "held",
        "verdict": "DONE",
        "machine": close.socket.gethostname(),
        "transcript": "verified",
        "events": [{"seq": sim.seq}],
    }
    data.update(
        title="test",
        summary="tested",
        verdict="DONE",
        repo="repo",
        branch="main",
        cwd="/",
        evidence=[],
        remaining="",
        seq=1,
    )
    launches = []
    monkeypatch.setattr(close, "launch", launches.append)
    close.retry(doc, data)
    assert launches[0]["seq"] == sim.seq
    sim.seq += 1
    with pytest.raises(close.Hold, match="target or turn changed"):
        close.retry(doc, data)
    assert len(launches) == 1


def test_metadata_only(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.setenv("CODEX_HOME", str(tmp_path))
    uid = "00000000-0000-0000-0000-000000000001"
    folder = tmp_path / "sessions/2026/12/28"
    folder.mkdir(parents=True)
    path = folder / f"rollout-{uid}.jsonl"
    path.write_text(
        close.json.dumps(
            {"type": "session_meta", "payload": {"id": uid, "cwd": "/test"}}
        )
        + "\ninvalid body"
    )
    assert close.history.locate("codex:" + uid) == (path, "/test")
    alias = folder / f"alias-{uid}.jsonl"
    alias.symlink_to(path)
    assert close.history.locate("codex:" + uid) == (path, "/test")
    alias.unlink()
    alias.write_text(path.read_text())
    assert close.history.locate("codex:" + uid) == (None, "")


def test_legacy_scan(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("BOKU_HOME", str(tmp_path / ".boku"))
    monkeypatch.setenv("CODEX_HOME", str(tmp_path / ".codex"))
    folder = close.history.legacy()
    folder.mkdir(parents=True)
    original = folder / "old.jsonl"
    contents = (
        '{"chat":"codex:00000000-0000-0000-0000-000000000001"}\n{"step":"closed"}\n'
    )
    original.write_text(contents)
    (folder / "bad.jsonl").write_text("invalid")
    monkeypatch.setattr(sys, "argv", ["history.py", "scan"])
    close.history.main()
    captured = capsys.readouterr()
    assert "bad.jsonl" in captured.err
    (doc,) = close.json.loads(captured.out)
    assert doc["state"] == "closed" and doc["verdict"] == "UNKNOWN"
    assert not doc["transcript"]
    assert original.read_text() == contents


def test_agy_identity(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    sim.provider = "agy"
    ids = {"abc"}
    monkeypatch.setattr(close.history, "agy_ids", lambda pid: ids.copy())

    def cli(*args: str) -> close.Record:
        result = sim.cli(*args)
        if args[:2] == ("agent", "get"):
            result["agent"].pop("agent_session", None)
        return result

    monkeypatch.setattr(close, "herdr", cli)
    data.update(close.capture("p", "agy:abc", False))
    for locks in (set(), {"abc", "other"}, {"other"}):
        ids = locks
        with pytest.raises(close.Hold):
            close.retire(data)
        assert sim.state == "done"
    ids = {"abc"}
    with pytest.raises(close.Hold, match="mismatch"):
        close.native(
            {
                "agent": "agy",
                "agent_session": {"kind": "id", "agent": "agy", "value": "other"},
            },
            20,
        )
    close.retire(data)
    assert sim.state == "gone"


def test_agy_history(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    import os
    import sqlite3

    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("BOKU_HOME", str(tmp_path / ".boku"))
    uid = "00000000-0000-0000-0000-000000000001"
    chat = "agy:" + uid
    base = close.history.agy_home()
    db = base / "conversations" / f"{uid}.db"
    db.parent.mkdir(parents=True)
    conn = sqlite3.connect(db)
    conn.execute("CREATE TABLE trajectory_meta(cascade_id TEXT)")
    assert close.history.locate(chat) == (None, "")
    conn.execute("INSERT INTO trajectory_meta VALUES(?)", (uid,))
    conn.commit()
    conn.close()
    lock = base / "presence" / f"{uid}.lock"
    lock.parent.mkdir()
    with lock.open("w"):
        assert close.history.transcript_open(os.getpid(), str(db))
    assert not close.history.transcript_open(os.getpid(), str(db))
    receipt = close.history.write({"chat": chat, "cwd": str(tmp_path)})
    doc = close.history.describe(receipt)
    assert doc["resume"] == "agy --conversation " + uid
    assert doc["transcript"] == str(db)
