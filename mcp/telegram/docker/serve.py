#!/opt/telegram-mcp/bin/python -I
"""Run the Telegram MCP daemon as the main process of a container.

The daemon exits when it has no usable login. Restarting the container then
would try the same login against Telegram again and again. Keep the container
up for `docker exec` instead, and start the daemon once a new login is saved.
If Telegram asks for a wait or is unavailable, try again every minute. The
daemon does not contact Telegram before the wait ends. After any other exit the
container ends, and its restart policy applies.
"""

import math
import signal
import subprocess
import sys
import time

from telegram_mcp.session_store import (
    LOGIN_REQUIRED_EXIT,
    RETRY_LATER_EXIT,
    State,
    drop_old_logins,
)

RETRY_SECONDS = 60


def main() -> None:
    state = State.discover()
    daemon: subprocess.Popen | None = None
    stopping = False

    def stop(*_: object) -> None:
        nonlocal stopping
        stopping = True
        if daemon is not None:
            daemon.terminate()

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    if ignored := drop_old_logins():
        print(
            f"Ignoring {', '.join(ignored)}. The container uses only saved logins. "
            "Remove the setting from .env.",
            file=sys.stderr,
        )
    while not stopping:
        saved = (state.tool / "secrets").stat().st_mtime_ns
        # Clients report this file. It can be left from the container's last run.
        state.start_error.unlink(missing_ok=True)
        daemon = subprocess.Popen(["telegram-mcp", "serve", *sys.argv[1:]])
        if stopping:  # The signal came before `daemon` was assigned.
            daemon.terminate()
        code = daemon.wait()
        if stopping:
            break
        if code == LOGIN_REQUIRED_EXIT:
            retry_at = math.inf
            print("Waiting for a new login. The daemon starts once it is saved.", file=sys.stderr)
        elif code == RETRY_LATER_EXIT:
            retry_at = time.monotonic() + RETRY_SECONDS
            print(f"Trying again in {RETRY_SECONDS} seconds.", file=sys.stderr)
        else:
            sys.exit(code)
        while not stopping and time.monotonic() < retry_at:
            if (state.tool / "secrets").stat().st_mtime_ns != saved:
                break
            time.sleep(0.5)


if __name__ == "__main__":
    main()
