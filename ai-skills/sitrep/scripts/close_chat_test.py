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
        self.busy = False
        self.draft = ""
        self.pending = False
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
        if action == "read":
            if not live:
                text = "❯ " + self.draft
            elif self.provider == "claude":
                text = "────\n❯ " + self.draft + "\n────\nINSERT"
            else:
                text = (
                    "› "
                    + (self.draft or "\x1b[2mAsk Codex to do anything\x1b[0m")
                    + "\nContext 2% used\n? for shortcuts INSERT"
                )
            return {"read": {"text": text, "revision": 5}}
        assert action == "send-keys" and rest[0] == "p"
        if kind == "agent" and self.provider == "codex":
            assert rest[-6:] == [
                "--guard-terminal",
                "original",
                "--guard-chat",
                "codex:abc",
                "--guard-revision",
                "5",
            ]
            rest = rest[:-6]
        keys = "".join(rest[1:])
        self.keys.append(keys)
        if keys == "ctrl+c":
            self.state = "done"
            self.seq += 1
        elif keys == "/exitenter" and self.pending:
            self.draft = "/exit"
        elif keys == "exitenter":
            assert self.state == "shell"
            self.state = "gone"
        else:
            assert self.state == "done"
            self.state = "shell"
            self.draft = ""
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
    monkeypatch.setattr(close, "shell_alone", lambda _: not sim.busy)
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
    sim.pending = provider == "codex"
    close.retire(data)
    assert sim.keys == ["/exitenter"] + (["enter"] if sim.pending else []) + [
        "exitenter"
    ]
    assert '"closed"' in (tmp_path / "receipt").read_text()


@pytest.mark.parametrize(
    ("attr", "value"),
    [
        ("draft", "unfinished"),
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
        assert sim.keys == ["ctrl+c", "/exitenter", "exitenter"]
    else:
        with pytest.raises(close.Hold, match="still running"):
            close.retire(data)
        assert not sim.keys


def test_interrupt_preserves_draft(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    sim, data = fixture(monkeypatch, tmp_path, state="working", interrupt=True)
    sim.draft = "unsent"
    with pytest.raises(close.Hold, match="draft"):
        close.retire(data)
    assert not sim.keys


def test_shell_job(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    sim.busy = True
    with pytest.raises(close.Hold, match="another process"):
        close.retire(data)
    assert sim.keys == ["/exitenter"]


def test_shell_draft(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    sim.state = "shell"
    sim.draft = "draft"
    with pytest.raises(close.Hold, match="empty shell"):
        close.exit_shell(data)
    assert not sim.keys


@pytest.mark.parametrize("verdict", ["CONTINUE", "report-only"])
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


@pytest.mark.parametrize("draft", ["", "unsent"])
def test_redraw_rechecks_prompt(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, draft: str
) -> None:
    sim, data = fixture(monkeypatch, tmp_path)
    redraw = True

    def cli(*args: str) -> close.Record:
        nonlocal redraw
        if redraw and args[:2] == ("agent", "send-keys"):
            redraw = False
            sim.draft = draft
            raise close.GuardMismatch("changed")
        return sim.cli(*args)

    monkeypatch.setattr(close, "herdr", cli)
    if draft:
        with pytest.raises(close.Hold, match="draft"):
            close.retire(data)
        assert not sim.keys
    else:
        close.retire(data)
        assert sim.keys == ["/exitenter", "exitenter"]
