"""Add the published native dependency to an MCP release checkout.

Run after source-tree tests. Development runs can use a locally built helper.
"""

import json
import sys
from pathlib import Path
from urllib.request import urlopen


def main() -> None:
    server, = sys.argv[1:]
    root = Path(__file__).resolve().parents[1]
    version = json.loads((root / "encrypt-secrets-version.json").read_text())["version"]
    if server in ("slack", "discord"):
        name = "@uniquedivine/encrypt-secrets"
        with urlopen(f"https://registry.npmjs.org/@uniquedivine%2fencrypt-secrets/{version}", timeout=15) as response:
            metadata = json.load(response)
        if metadata.get("version") != version or len(metadata.get("optionalDependencies", {})) != 4:
            raise SystemExit("The native helper release is incomplete")
        path = root / server / "package.json"
        manifest = json.loads(path.read_text())
        manifest.setdefault("dependencies", {})[name] = version
        path.write_text(json.dumps(manifest, indent=2) + "\n")
    elif server == "telegram":
        name = "uniquedivine-encrypt-secrets"
        with urlopen(f"https://pypi.org/pypi/{name}/{version}/json", timeout=15) as response:
            metadata = json.load(response)
        if len(metadata.get("urls", [])) != 6:
            raise SystemExit("The native helper wheel release is incomplete")
        path = root / server / "pyproject.toml"
        text = path.read_text()
        marker = "\ndependencies = [\n"
        if text.count(marker) != 1:
            raise SystemExit("Telegram project dependency table missing")
        path.write_text(text.replace(marker, f'{marker}    "{name}=={version}",\n', 1))
    else:
        raise SystemExit(f"Unknown MCP: {server}")


if __name__ == "__main__":
    main()
