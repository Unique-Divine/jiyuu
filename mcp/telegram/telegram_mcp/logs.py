"""Command ``telegram-mcp logs``: print recorded tool calls as JSON lines.

It only reads files, so it works while the daemon is stopped.
"""

from __future__ import annotations

import argparse
from collections import Counter, deque
from collections.abc import Iterator
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import re
import sys
from typing import Any

from .call_history import default_root, read_rows

Row = dict[str, Any]
DEFAULT_COUNT = 20
AGENT_VARIABLES = ("CODEX_THREAD_ID", "CLAUDE_CODE_SESSION_ID")
"""Each names the chat that a shell belongs to."""
CALL_FIELDS = (
    "requestId",
    "tool",
    "action",
    "agent",
    "agentId",
    "accountId",
    "accountIds",
    "outcome",
    "code",
    "errorClass",
    "where",
    "waitSeconds",
    "durationMs",
    "version",
)
_AGE = re.compile(r"(\d{1,6})([mhd])")
_UNITS = {"m": "minutes", "h": "hours", "d": "days"}


def _since(text: str) -> datetime:
    if matched := _AGE.fullmatch(text):
        age = timedelta(**{_UNITS[matched[2]]: int(matched[1])})
        return datetime.now(timezone.utc) - age
    try:
        # Python 3.10 does not read the "Z" that the output uses.
        return datetime.fromisoformat(text.replace("Z", "+00:00")).astimezone(timezone.utc)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"{text!r} is not a time. Use 15m, 2h, 7d, or a date such as 2027-01-31T09:00"
        ) from None


def _count(text: str) -> int:
    if not text.isdecimal() or not int(text):
        raise argparse.ArgumentTypeError("use a number above 0")
    return int(text)


EXAMPLES = """\
examples:
  telegram-mcp logs --since 15m                   every chat's calls in the last 15 minutes
  telegram-mcp logs --self --since 15m            only this agent chat's calls
  telegram-mcp logs --tool chat_read --since 7d    one tool over the last week
  telegram-mcp logs -n 100                        the last 100 calls
  telegram-mcp logs --since 1d |                  only the calls that didn't complete
    jq -c 'select(.event == "call" and .outcome != "completed")'

A failed call has `code`, `errorClass` and `where`. Messages and inputs are never recorded.
"""


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="telegram-mcp logs",
        description="Print recent tool calls and connection changes as JSON lines, oldest first.",
        epilog=EXAMPLES,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    who = parser.add_mutually_exclusive_group()
    who.add_argument(
        "--self", action="store_true", dest="own", help="only calls from this agent chat"
    )
    who.add_argument(
        "--agent", metavar="ID", help="only calls from this Claude Code session or Codex thread"
    )
    parser.add_argument("--tool", metavar="NAME", help="only calls to this tool")
    parser.add_argument(
        "--since", metavar="TIME", type=_since, help="15m, 2h, 7d, or a date and time"
    )
    parser.add_argument("--id", metavar="ID", help="one call, by the requestId in its error")
    parser.add_argument(
        "-n",
        metavar="N",
        type=_count,
        dest="count",
        help=f"how many calls (default: {DEFAULT_COUNT}, or all of them with --since)",
    )
    return parser


def _entries(root: Path, since: datetime | None) -> Iterator[Row]:
    """Join each call's rows into one entry, in the order that things started."""
    calls: dict[str, Row] = {}
    entries: list[Row] = []
    for row in read_rows(root, {"mcp"}, since.date() if since else None):
        event, request_id = row.get("event"), row.get("requestId")
        if event == "connection.state":
            entry = {
                "ts": row["ts"],
                "event": "connection",
                "account": row.get("account"),
                "state": row.get("outcome"),
            }
            if "errorClass" in row:
                entry["errorClass"] = row["errorClass"]
            entries.append(entry)
        elif event == "call.start" and request_id:
            # The history can't tell a running call from one that was cut off.
            entry = {**row, "event": "call", "tool": row.get("method"), "outcome": "unfinished"}
            calls[request_id] = entry
            entries.append(entry)
        elif event == "call.end" and request_id in calls:
            calls[request_id].update(
                {key: value for key, value in row.items() if key not in ("ts", "event")}
            )
    for entry in entries:
        if since is None or datetime.fromisoformat(entry["ts"].replace("Z", "+00:00")) >= since:
            yield entry


def _telegram_requests(root: Path, calls: deque[Row]) -> dict[str, list[Row]]:
    """What the calls that did not complete asked Telegram for, and how that ended."""
    unfinished = {call["requestId"] for call in calls if call["outcome"] != "completed"}
    if not unfinished:
        return {}
    first = datetime.fromisoformat(calls[0]["ts"][:10]).date()
    counts: dict[str, Counter[tuple[str, str, str | None]]] = {}
    for row in read_rows(root, {"rpc"}, first):
        parent = row.get("parentId")
        if isinstance(parent, str) and parent in unfinished and row.get("event") == "call.end":
            key = (row["method"], row["outcome"], row.get("code"))
            counts.setdefault(parent, Counter())[key] += 1
    return {
        parent: [
            {"method": method, "outcome": outcome, **({"code": code} if code else {}), "count": n}
            for (method, outcome, code), n in counter.items()
        ]
        for parent, counter in counts.items()
    }


def show(argv: list[str]) -> int:
    parser = _parser()
    args = parser.parse_args(argv)
    own = None
    if args.own:
        chats = {name: os.environ[name] for name in AGENT_VARIABLES if os.environ.get(name)}
        if not chats:
            parser.error(
                "--self works only in a Claude Code or Codex chat. Use --since 15m, or --agent ID."
            )
        if len(chats) > 1:
            # One agent started the other, and nothing says which of them is asking.
            parser.error(
                "--self can't tell which chat is asking, because this shell belongs to two. "
                'Use --agent "$CODEX_THREAD_ID" or --agent "$CLAUDE_CODE_SESSION_ID".'
            )
        (own,) = chats.values()
    root = default_root()

    def matches(call: Row) -> bool:
        agent_id = call.get("agentId", "")
        return (
            (own is None or agent_id == own)
            and (args.agent is None or agent_id.startswith(args.agent))
            and (args.tool is None or call["tool"] == args.tool)
            and (args.id is None or call["requestId"].startswith(args.id))
        )

    limit = args.count or (None if args.since else DEFAULT_COUNT)
    found: deque[Row] = deque()
    calls: deque[Row] = deque()
    for entry in reversed(list(_entries(root, args.since))):
        if entry["event"] == "connection":
            # An outage explains failures that no filter on calls would show.
            if args.id is None:
                found.appendleft(entry)
        elif matches(entry):
            if len(calls) == limit:
                break
            calls.appendleft(entry)
            found.appendleft(entry)

    requests = _telegram_requests(root, calls)
    for entry in found:
        if entry["event"] == "call":
            request_id = entry["requestId"]
            entry = {
                "ts": entry["ts"],
                "event": "call",
                **{key: entry[key] for key in CALL_FIELDS if key in entry},
            }
            if request_id in requests:
                entry["telegram"] = requests[request_id]
        print(json.dumps(entry, separators=(",", ":")))
    if not calls:
        hint = (
            " After /clear, Claude Code has a new ID but its Telegram client keeps the old one: "
            "see agentId in mcp_info, and use --agent. To see every agent's calls, use --since 15m."
            if args.own
            else ""
        )
        print(f"No matching calls in {root}.{hint}", file=sys.stderr)
    return 1 if args.id and not calls else 0
