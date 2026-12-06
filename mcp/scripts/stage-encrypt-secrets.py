"""Add the optional native dependency to a Slack or Discord release checkout."""

import json
import sys
from pathlib import Path

server, = sys.argv[1:]
if server not in ("slack", "discord"):
    raise SystemExit("Expected slack or discord")

root = Path(__file__).resolve().parents[1]
version = json.loads((root / "encrypt-secrets-version.json").read_text())["version"]
path = root / server / "package.json"
manifest = json.loads(path.read_text())
manifest.setdefault("optionalDependencies", {})["@uniquedivine/encrypt-secrets"] = version
path.write_text(json.dumps(manifest, indent=2) + "\n")
