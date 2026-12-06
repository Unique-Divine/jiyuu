"""Copy the pinned helper manifest and TypeScript resolver into MCP packages."""

from pathlib import Path
import sys

root = Path(__file__).resolve().parents[1]
packages = [root / "slack/lib", root / "discord/src", root / "telegram/telegram_mcp"]
copies = [
    (root / "encrypt-secrets-version.json", package / "encrypt-secrets-version.json")
    for package in packages
]
copies += [
    (root / "scripts/encrypt-secrets-helper.ts", package / "encrypt-secrets-helper.ts")
    for package in packages[:2]
]

for source, destination in copies:
    data = source.read_bytes()
    if "--check" in sys.argv:
        if not destination.is_file() or data != destination.read_bytes():
            raise SystemExit(f"Helper source copy is stale: {destination.relative_to(root)}")
    else:
        destination.write_bytes(data)
