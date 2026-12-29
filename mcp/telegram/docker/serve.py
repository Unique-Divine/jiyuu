#!/opt/telegram-mcp/bin/python -I
"""Run the Telegram MCP daemon as the main process of a container.

The daemon exits when it has no usable login. Restarting the container then
would try the same login against Telegram again and again. Keep the container
up for `docker exec` instead, and start the daemon once a new login is saved.
After any other failure the container exits, and its restart policy applies.
"""

import signal
import subprocess
import sys
import time

from telegram_mcp.session_store import State, StoreError, lock_file


def saved_logins(state: State) -> dict[str, int]:
    return {path.name: path.stat().st_mtime_ns for path in (state.tool / "secrets").iterdir()}


def main() -> None:
    state = State.discover()
    daemon: subprocess.Popen | None = None

    def stop(*_: object) -> None:
        if daemon is None or daemon.returncode is not None:
            sys.exit(0)
        daemon.terminate()

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    # A container that was killed leaves its socket behind.
    state.mcp_socket.unlink(missing_ok=True)
    while True:
        logins = saved_logins(state)
        # Clients take this lock to start a daemon. Hold it until this one
        # listens, so that they wait for it.
        with lock_file(state, "mcp-start.lock", "A client is starting a daemon", timeout=60):
            daemon = subprocess.Popen(["telegram-mcp", "serve", *sys.argv[1:]])
            while daemon.poll() is None and not state.mcp_socket.exists():
                time.sleep(0.05)
        code = daemon.wait()
        problem = state.start_error.read_text() if state.start_error.exists() else ""
        if not code or not problem.startswith("The Telegram login"):
            sys.exit(code)
        print("Waiting for a new login. The daemon starts once it is saved.", file=sys.stderr)
        while saved_logins(state) == logins:
            time.sleep(1)


if __name__ == "__main__":
    try:
        main()
    except StoreError as error:
        sys.exit(str(error))
