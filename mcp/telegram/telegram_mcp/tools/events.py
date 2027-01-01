"""Event-driven incoming-message tracking + debounce (settle window).

Lets agents react to new client messages instead of polling. A Telethon
NewMessage(incoming=True) handler records incoming private (non-bot, non-self)
messages per account and chat in each MCP session's inbox. The two tools below
expose them, with wait_for_settled_message debouncing a burst (several messages
typed in a row) into a single settled event.
"""

from functools import partial
import json
import logging
import time

from telethon import events as _events
from telethon import utils

from sanitize import sanitize_name
from telegram_mcp.connection import leave_owner_context
from telegram_mcp.inbox import Inbox, record
from telegram_mcp.runtime import *  # mcp, clients, ToolAnnotations, log_and_format_error


def _no_event(label: str) -> str:
    """Report that no message came, and whether some could be late."""
    owner = getattr(get_client(label), "owner", None)
    if owner is not None:
        owner.raise_if_final()
    reason = "timeout" if owner is None or owner.state == "ready" else "offline"
    return json.dumps({"event": False, "reason": reason}, ensure_ascii=False)


async def _on_new_incoming(account: str, event) -> None:
    """Record incoming private (non-bot, non-self) messages for the debounce tools."""
    leave_owner_context()
    try:
        if not event.is_private:
            return
        sender = await event.get_sender()
        if sender is None:
            return
        if getattr(sender, "bot", False) or getattr(sender, "is_self", False):
            return
        record(
            account,
            event.chat_id,
            event.message.id,
            sanitize_name(utils.get_display_name(sender)) or str(event.chat_id),
            getattr(sender, "username", None),
        )
    except Exception as error:
        logger.error(f"An incoming message was not recorded ({type(error).__name__})")


def register_incoming_handlers() -> None:
    """Attach the incoming-message handler to every client in ``clients``.

    The daemon calls this after loading its accounts and before connecting.
    """
    for label, cl in clients.items():
        cl.add_event_handler(partial(_on_new_incoming, label), _events.NewMessage(incoming=True))


def _chat_fields(account: str, chat_id: int) -> dict[str, str | int]:
    """Identify a chat, naming the account only when there is more than one."""
    return {"account": account, "chat_id": chat_id} if is_multi_mode() else {"chat_id": chat_id}


@mcp.tool(
    annotations=ToolAnnotations(
        title="Wait For New Message", openWorldHint=True, readOnlyHint=True
    )
)
async def wait_for_new_message(
    ctx: Context, timeout: float = 50.0, account: Account = None
) -> str:
    """
    Block until a new incoming private message from a non-bot user arrives, then
    return immediately with the list of chats that currently have pending
    (unprocessed) incoming messages. If nothing arrives within `timeout` seconds,
    returns {"event": false, "reason": "timeout"}, or "offline" when Telegram is
    unreachable. Lets the agent react to events instead of polling. The next call
    waits for a message newer than this result. Does NOT consume the pending set —
    use wait_for_settled_message to consume a debounced burst. Other agents' calls
    don't affect yours.

    Args:
        timeout: Max seconds to block (default 50).
    """
    try:
        inbox: Inbox = ctx.request_context.lifespan_context
        label = account_label(account)
        reported = inbox.reported[label]
        deadline = time.time() + timeout
        while inbox.received[label] == reported or not (pending := inbox.chats_of(label)):
            remaining = deadline - time.time()
            if inbox.stopping or remaining <= 0:
                return _no_event(label)
            await inbox.wait(remaining)
        inbox.reported[label] = inbox.received[label]
        chats = [
            {
                **_chat_fields(label, chat_id),
                "name": burst.name,
                "username": burst.username,
                "count": burst.count,
                "last_message_id": burst.last_id,
            }
            for chat_id, burst in pending.items()
        ]
        return json.dumps({"event": True, "pending_chats": chats}, ensure_ascii=False)
    except Exception as e:
        return log_and_format_error("wait_for_new_message", e)


@mcp.tool(
    annotations=ToolAnnotations(
        title="Wait For Settled Message", openWorldHint=True, readOnlyHint=True
    )
)
async def wait_for_settled_message(
    ctx: Context, settle_ms: int = 6000, max_wait_ms: int = 50000, account: Account = None
) -> str:
    """
    Event-driven, DEBOUNCED wait. Blocks until some private user chat has received
    one or more incoming messages AND then gone quiet for `settle_ms` — so a client
    who types several messages (or sends file + text) in a row is delivered as ONE
    settled burst instead of waking the agent on every message. Returns that chat's
    burst summary and removes it from the pending set, so the next call returns the
    next settled chat. If no chat settles within `max_wait_ms`, returns
    {"event": false, "reason": "timeout"}, or "offline" when Telegram is
    unreachable (caller should simply call again).

    Recommended usage (replaces blind per-minute polling): call this, get a settled
    chat, process it (read full history -> draft -> notify -> mark read), call again.

    Args:
        settle_ms: Quiet period after the LAST message before a burst is "settled"
            (default 6000 = 6s). Each new message in the chat resets this timer.
        max_wait_ms: Max total time to block before returning a timeout (default 50000).
    """
    try:
        inbox: Inbox = ctx.request_context.lifespan_context
        label = account_label(account)
        settle = settle_ms / 1000.0
        deadline = time.time() + max_wait_ms / 1000.0
        while True:
            now = time.time()
            pending = inbox.chats_of(label)
            for chat_id, burst in pending.items():
                if now - burst.last_ts >= settle:
                    del inbox.chats[label, chat_id]
                    return json.dumps(
                        {
                            "event": True,
                            **_chat_fields(label, chat_id),
                            "name": burst.name,
                            "username": burst.username,
                            "message_count": burst.count,
                            "first_message_id": burst.first_id,
                            "last_message_id": burst.last_id,
                            "burst_seconds": round(burst.last_ts - burst.first_ts, 2),
                        },
                        ensure_ascii=False,
                    )
            if inbox.stopping or now >= deadline:
                return _no_event(label)
            # Wake when the next chat would settle, or sooner for a new message.
            settles = (burst.last_ts + settle for burst in pending.values())
            await inbox.wait(min([deadline, *settles]) - now)
    except Exception as e:
        return log_and_format_error("wait_for_settled_message", e)


__all__ = ["wait_for_new_message", "wait_for_settled_message", "register_incoming_handlers"]
